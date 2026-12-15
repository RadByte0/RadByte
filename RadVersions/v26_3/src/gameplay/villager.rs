//! Villager professions, merchant trade offers, XP leveling, restocking,
//! workstation claiming, schedules, and trade persistence.
//!
//! This module is the **single authoritative** villager implementation
//! (spec §4.7 consolidation): the runtime store
//! (`ServerState.villagers`) already holds [`VillagerMerchant`] here, and
//! the profession-from-workstation table, daily schedule, level
//! thresholds, golem-spawn rule, and raid state that used to duplicate
//! it in `world::villagers` now live here too. `world::villagers` is a
//! re-export shim delegating to this module; do not add logic there.

use std::collections::BTreeMap;

use rad_core::nbt::NbtTag;

/// Villager professions supported for trading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VillagerProfession {
    /// No profession (no workstation claimed yet); has no trade offers.
    Unemployed,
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
    /// Buys sticks/flint, sells bows/arrows.
    Fletcher,
    /// Buys coal/iron, sells iron/gold/diamond armour.
    Armorer,
    /// Buys raw meats, sells cooked meats.
    Butcher,
    /// Buys paper/compass, sells maps.
    Cartographer,
    /// Buys leather/flint, sells leather armour/saddles.
    Leatherworker,
    /// Buys wool, sells shears/beds/paintings.
    Shepherd,
    /// Buys coal/iron, sells iron/diamond weapons.
    Weaponsmith,
    /// Buys raw fish, sells cooked fish/boats.
    Fisherman,
}

impl VillagerProfession {
    /// Namespaced entity/profession ID for persistence and commands.
    #[must_use]
    pub const fn resource_name(self) -> &'static str {
        match self {
            Self::Unemployed => "minecraft:none",
            Self::Farmer => "minecraft:farmer",
            Self::Librarian => "minecraft:librarian",
            Self::Toolsmith => "minecraft:toolsmith",
            Self::Cleric => "minecraft:cleric",
            Self::Mason => "minecraft:mason",
            Self::Fletcher => "minecraft:fletcher",
            Self::Armorer => "minecraft:armorer",
            Self::Butcher => "minecraft:butcher",
            Self::Cartographer => "minecraft:cartographer",
            Self::Leatherworker => "minecraft:leatherworker",
            Self::Shepherd => "minecraft:shepherd",
            Self::Weaponsmith => "minecraft:weaponsmith",
            Self::Fisherman => "minecraft:fisherman",
        }
    }

    /// Parses a profession from its resource name (with or without the
    /// `minecraft:` prefix).
    #[must_use]
    pub fn from_resource_name(name: &str) -> Option<Self> {
        let bare = name
            .trim()
            .strip_prefix("minecraft:")
            .unwrap_or(name.trim());
        Some(match bare {
            "none" | "unemployed" => Self::Unemployed,
            "farmer" => Self::Farmer,
            "librarian" => Self::Librarian,
            "toolsmith" => Self::Toolsmith,
            "cleric" => Self::Cleric,
            "mason" => Self::Mason,
            "fletcher" => Self::Fletcher,
            "armorer" => Self::Armorer,
            "butcher" => Self::Butcher,
            "cartographer" => Self::Cartographer,
            "leatherworker" => Self::Leatherworker,
            "shepherd" => Self::Shepherd,
            "weaponsmith" => Self::Weaponsmith,
            "fisherman" => Self::Fisherman,
            _ => return None,
        })
    }

    /// Profession granted by claiming the given workstation block name
    /// (merged here from the former `world::villagers` table).
    #[must_use]
    pub fn from_workstation_block(name: &str) -> Option<Self> {
        let bare = name.strip_prefix("minecraft:").unwrap_or(name);
        Some(match bare {
            "composter" => Self::Farmer,
            "lectern" => Self::Librarian,
            "smithing_table" => Self::Toolsmith,
            "fletching_table" => Self::Fletcher,
            "blast_furnace" => Self::Armorer,
            "smoker" => Self::Butcher,
            "cartography_table" => Self::Cartographer,
            "brewing_stand" => Self::Cleric,
            "cauldron" => Self::Leatherworker,
            "loom" => Self::Shepherd,
            "stonecutter" => Self::Mason,
            "grindstone" => Self::Weaponsmith,
            "barrel" => Self::Fisherman,
            _ => return None,
        })
    }

    /// Workstation block that grants this profession, if any.
    #[must_use]
    pub const fn workstation_block(self) -> Option<&'static str> {
        Some(match self {
            Self::Unemployed => return None,
            Self::Farmer => "minecraft:composter",
            Self::Librarian => "minecraft:lectern",
            Self::Toolsmith => "minecraft:smithing_table",
            Self::Fletcher => "minecraft:fletching_table",
            Self::Armorer => "minecraft:blast_furnace",
            Self::Butcher => "minecraft:smoker",
            Self::Cartographer => "minecraft:cartography_table",
            Self::Cleric => "minecraft:brewing_stand",
            Self::Leatherworker => "minecraft:cauldron",
            Self::Shepherd => "minecraft:loom",
            Self::Mason => "minecraft:stonecutter",
            Self::Weaponsmith => "minecraft:grindstone",
            Self::Fisherman => "minecraft:barrel",
        })
    }
}

/// Daily villager activity windows by `day_time` (`0..24_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VillagerSchedule {
    /// At the workstation (trades can restock).
    Work,
    /// Socialising with other villagers.
    Gossip,
    /// Sleeping.
    Sleep,
    /// Wandering/meeting point.
    Wander,
}

impl VillagerSchedule {
    /// Schedule slot for a world `day_time` tick count.
    #[must_use]
    pub fn for_day_time(day_time: i64) -> Self {
        let t = day_time.rem_euclid(24_000);
        if t >= 12_000 {
            Self::Sleep
        } else if (2_000..9_000).contains(&t) {
            Self::Work
        } else if (9_000..11_000).contains(&t) {
            Self::Gossip
        } else {
            Self::Wander
        }
    }
}

/// Villager tier names (`1` = Novice .. `5` = Master).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VillagerLevel {
    /// Tier 1.
    Novice = 1,
    /// Tier 2.
    Apprentice = 2,
    /// Tier 3.
    Journeyman = 3,
    /// Tier 4.
    Expert = 4,
    /// Tier 5.
    Master = 5,
}

impl VillagerLevel {
    /// Tier for accumulated villager XP.
    #[must_use]
    pub const fn from_xp(xp: u32) -> Self {
        if xp >= 250 {
            Self::Master
        } else if xp >= 150 {
            Self::Expert
        } else if xp >= 70 {
            Self::Journeyman
        } else if xp >= 10 {
            Self::Apprentice
        } else {
            Self::Novice
        }
    }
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

    fn new(
        buy_a: (&'static str, i32),
        buy_b: Option<(&'static str, i32)>,
        sell: (&'static str, i32),
        max_uses: i32,
        villager_xp: i32,
    ) -> Self {
        Self {
            buy_a: TradeItem {
                item_name: buy_a.0,
                count: buy_a.1,
            },
            buy_b: buy_b.map(|(item_name, count)| TradeItem { item_name, count }),
            sell: TradeItem {
                item_name: sell.0,
                count: sell.1,
            },
            uses: 0,
            max_uses,
            villager_xp,
        }
    }
}

/// Deterministic offer for `profession` at merchant `tier` (`1..=5`), or
/// `None` for the unemployed (no offers) and out-of-range tiers. Tables
/// are fixed data (no RNG), so every villager of a profession/level
/// offers exactly the same trades in the same order.
#[must_use]
pub fn offer_table(profession: VillagerProfession, tier: u8) -> Option<MerchantOffer> {
    use VillagerProfession as P;
    let offer = match (profession, tier) {
        (P::Unemployed, _) => return None,
        (P::Farmer, 1) => MerchantOffer::new(
            ("minecraft:wheat", 20),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Farmer, 2) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:bread", 6),
            16,
            5,
        ),
        (P::Farmer, 3) => MerchantOffer::new(
            ("minecraft:pumpkin", 6),
            None,
            ("minecraft:emerald", 1),
            16,
            10,
        ),
        (P::Farmer, 4) => MerchantOffer::new(
            ("minecraft:emerald", 3),
            None,
            ("minecraft:golden_carrot", 3),
            12,
            15,
        ),
        (P::Farmer, 5) => MerchantOffer::new(
            ("minecraft:melon", 6),
            None,
            ("minecraft:emerald", 1),
            12,
            20,
        ),
        (P::Librarian, 1) => MerchantOffer::new(
            ("minecraft:paper", 24),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Librarian, 2) => MerchantOffer::new(
            ("minecraft:emerald", 9),
            None,
            ("minecraft:bookshelf", 1),
            12,
            5,
        ),
        (P::Librarian, 3) => MerchantOffer::new(
            ("minecraft:emerald", 5),
            None,
            ("minecraft:book", 4),
            12,
            10,
        ),
        (P::Librarian, 4) => MerchantOffer::new(
            ("minecraft:emerald", 20),
            None,
            ("minecraft:enchanted_book", 1),
            12,
            15,
        ),
        (P::Librarian, 5) => MerchantOffer::new(
            ("minecraft:emerald", 3),
            None,
            ("minecraft:glass", 4),
            12,
            20,
        ),
        (P::Toolsmith, 1) => MerchantOffer::new(
            ("minecraft:coal", 15),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Toolsmith, 2) => MerchantOffer::new(
            ("minecraft:emerald", 4),
            None,
            ("minecraft:iron_pickaxe", 1),
            12,
            10,
        ),
        (P::Toolsmith, 3) => MerchantOffer::new(
            ("minecraft:iron_ingot", 4),
            None,
            ("minecraft:emerald", 1),
            12,
            10,
        ),
        (P::Toolsmith, 4) => MerchantOffer::new(
            ("minecraft:emerald", 7),
            None,
            ("minecraft:iron_chestplate", 1),
            12,
            15,
        ),
        (P::Toolsmith, 5) => MerchantOffer::new(
            ("minecraft:emerald", 36),
            None,
            ("minecraft:diamond_pickaxe", 1),
            12,
            30,
        ),
        (P::Cleric, 1) => MerchantOffer::new(
            ("minecraft:rotten_flesh", 32),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Cleric, 2) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:lapis_lazuli", 4),
            12,
            5,
        ),
        (P::Cleric, 3) => MerchantOffer::new(
            ("minecraft:emerald", 7),
            None,
            ("minecraft:ender_pearl", 1),
            12,
            10,
        ),
        (P::Cleric, 4) => MerchantOffer::new(
            ("minecraft:emerald", 5),
            None,
            ("minecraft:glowstone", 4),
            12,
            15,
        ),
        (P::Cleric, 5) => MerchantOffer::new(
            ("minecraft:gold_ingot", 3),
            None,
            ("minecraft:emerald", 1),
            12,
            20,
        ),
        (P::Mason, 1) => MerchantOffer::new(
            ("minecraft:clay_ball", 10),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Mason, 2) => MerchantOffer::new(
            ("minecraft:stone", 20),
            None,
            ("minecraft:emerald", 1),
            16,
            10,
        ),
        (P::Mason, 3) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:brick", 4),
            12,
            10,
        ),
        (P::Mason, 4) => MerchantOffer::new(
            ("minecraft:emerald", 3),
            None,
            ("minecraft:quartz", 4),
            12,
            15,
        ),
        (P::Mason, 5) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:terracotta", 4),
            12,
            20,
        ),
        (P::Fletcher, 1) => MerchantOffer::new(
            ("minecraft:stick", 32),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Fletcher, 2) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:flint", 4),
            16,
            5,
        ),
        (P::Fletcher, 3) => {
            MerchantOffer::new(("minecraft:emerald", 3), None, ("minecraft:bow", 1), 12, 10)
        }
        (P::Fletcher, 4) => MerchantOffer::new(
            ("minecraft:string", 14),
            None,
            ("minecraft:emerald", 1),
            12,
            15,
        ),
        (P::Fletcher, 5) => MerchantOffer::new(
            ("minecraft:emerald", 7),
            None,
            ("minecraft:arrow", 16),
            12,
            20,
        ),
        (P::Armorer, 1) => {
            MerchantOffer::new(("minecraft:coal", 4), None, ("minecraft:emerald", 1), 16, 2)
        }
        (P::Armorer, 2) => MerchantOffer::new(
            ("minecraft:emerald", 7),
            None,
            ("minecraft:iron_leggings", 1),
            12,
            10,
        ),
        (P::Armorer, 3) => MerchantOffer::new(
            ("minecraft:iron_ingot", 4),
            None,
            ("minecraft:emerald", 1),
            12,
            10,
        ),
        (P::Armorer, 4) => MerchantOffer::new(
            ("minecraft:emerald", 9),
            None,
            ("minecraft:iron_chestplate", 1),
            12,
            15,
        ),
        (P::Armorer, 5) => MerchantOffer::new(
            ("minecraft:emerald", 36),
            None,
            ("minecraft:diamond_chestplate", 1),
            12,
            30,
        ),
        (P::Butcher, 1) => MerchantOffer::new(
            ("minecraft:chicken", 7),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Butcher, 2) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:cooked_chicken", 2),
            16,
            5,
        ),
        (P::Butcher, 3) => MerchantOffer::new(
            ("minecraft:porkchop", 7),
            None,
            ("minecraft:emerald", 1),
            16,
            10,
        ),
        (P::Butcher, 4) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:cooked_porkchop", 2),
            12,
            15,
        ),
        (P::Butcher, 5) => MerchantOffer::new(
            ("minecraft:rabbit_hide", 3),
            None,
            ("minecraft:emerald", 1),
            12,
            20,
        ),
        (P::Cartographer, 1) => MerchantOffer::new(
            ("minecraft:paper", 24),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Cartographer, 2) => {
            MerchantOffer::new(("minecraft:emerald", 7), None, ("minecraft:map", 1), 12, 10)
        }
        (P::Cartographer, 3) => MerchantOffer::new(
            ("minecraft:compass", 1),
            None,
            ("minecraft:emerald", 1),
            16,
            10,
        ),
        (P::Cartographer, 4) => MerchantOffer::new(
            ("minecraft:emerald", 13),
            None,
            ("minecraft:map", 1),
            12,
            15,
        ),
        (P::Cartographer, 5) => MerchantOffer::new(
            ("minecraft:emerald", 7),
            None,
            ("minecraft:glass_pane", 8),
            12,
            20,
        ),
        (P::Leatherworker, 1) => MerchantOffer::new(
            ("minecraft:leather", 6),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Leatherworker, 2) => MerchantOffer::new(
            ("minecraft:emerald", 7),
            None,
            ("minecraft:leather_chestplate", 1),
            12,
            10,
        ),
        (P::Leatherworker, 3) => MerchantOffer::new(
            ("minecraft:rabbit_hide", 3),
            None,
            ("minecraft:emerald", 1),
            12,
            10,
        ),
        (P::Leatherworker, 4) => MerchantOffer::new(
            ("minecraft:emerald", 6),
            None,
            ("minecraft:saddle", 1),
            12,
            15,
        ),
        (P::Leatherworker, 5) => MerchantOffer::new(
            ("minecraft:emerald", 7),
            None,
            ("minecraft:leather_boots", 1),
            12,
            20,
        ),
        (P::Shepherd, 1) => MerchantOffer::new(
            ("minecraft:white_wool", 18),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Shepherd, 2) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:shears", 1),
            12,
            5,
        ),
        (P::Shepherd, 3) => MerchantOffer::new(
            ("minecraft:red_wool", 18),
            None,
            ("minecraft:emerald", 1),
            16,
            10,
        ),
        (P::Shepherd, 4) => MerchantOffer::new(
            ("minecraft:emerald", 7),
            None,
            ("minecraft:painting", 1),
            12,
            15,
        ),
        (P::Shepherd, 5) => MerchantOffer::new(
            ("minecraft:emerald", 3),
            None,
            ("minecraft:white_bed", 1),
            12,
            20,
        ),
        (P::Weaponsmith, 1) => MerchantOffer::new(
            ("minecraft:coal", 15),
            None,
            ("minecraft:emerald", 1),
            16,
            2,
        ),
        (P::Weaponsmith, 2) => MerchantOffer::new(
            ("minecraft:emerald", 4),
            None,
            ("minecraft:iron_axe", 1),
            12,
            10,
        ),
        (P::Weaponsmith, 3) => MerchantOffer::new(
            ("minecraft:iron_ingot", 4),
            None,
            ("minecraft:emerald", 1),
            12,
            10,
        ),
        (P::Weaponsmith, 4) => MerchantOffer::new(
            ("minecraft:emerald", 8),
            None,
            ("minecraft:iron_sword", 1),
            12,
            15,
        ),
        (P::Weaponsmith, 5) => MerchantOffer::new(
            ("minecraft:emerald", 36),
            None,
            ("minecraft:diamond_sword", 1),
            12,
            30,
        ),
        (P::Fisherman, 1) => {
            MerchantOffer::new(("minecraft:cod", 6), None, ("minecraft:emerald", 1), 16, 2)
        }
        (P::Fisherman, 2) => MerchantOffer::new(
            ("minecraft:emerald", 1),
            None,
            ("minecraft:cooked_cod", 2),
            16,
            5,
        ),
        (P::Fisherman, 3) => MerchantOffer::new(
            ("minecraft:salmon", 6),
            None,
            ("minecraft:emerald", 1),
            16,
            10,
        ),
        (P::Fisherman, 4) => MerchantOffer::new(
            ("minecraft:emerald", 3),
            None,
            ("minecraft:oak_boat", 1),
            12,
            15,
        ),
        (P::Fisherman, 5) => MerchantOffer::new(
            ("minecraft:emerald", 5),
            None,
            ("minecraft:fishing_rod", 1),
            12,
            20,
        ),
        _ => return None,
    };
    Some(offer)
}

/// Maximum restocks per villager per day.
pub const MAX_RESTOCKS_PER_DAY: u8 = 2;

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
    /// Restocks used on `restock_day` (reset when the day rolls over).
    pub restocks_today: u8,
    /// Day index (`day_time / 24_000`) of the last restock accounting.
    pub restock_day: i64,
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
            restocks_today: 0,
            restock_day: -1,
        };
        merchant.unlock_tier_offers(1);
        merchant
    }

    /// Tier enum for the current level.
    #[must_use]
    pub const fn villager_level(&self) -> VillagerLevel {
        match self.level {
            5 => VillagerLevel::Master,
            4 => VillagerLevel::Expert,
            3 => VillagerLevel::Journeyman,
            2 => VillagerLevel::Apprentice,
            _ => VillagerLevel::Novice,
        }
    }

    /// Executes trade at `offer_index` if available and advances villager XP/level.
    ///
    /// Note: this only mutates villager state; it does not touch any
    /// player inventory. Use [`Self::execute_trade_with_inventory`] for
    /// the conservation-checked form.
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

    /// Executes a trade against a player inventory through callbacks,
    /// conserving items: payment is verified first, consumed, and the
    /// reward granted; if granting the reward fails (or a mid-trade
    /// consume fails) consumed items are refunded through `give` so no
    /// items are created or destroyed by a failed trade.
    ///
    /// `has(item, count)`, `consume(item, count)` and
    /// `give(item, count)` operate on item resource names; `give`
    /// returning `false` means "cannot accept" (e.g. inventory full).
    /// Implementations must accept refunds into slots vacated by the
    /// just-consumed payment, otherwise a failed reward grant cannot
    /// be made whole.
    /// # Errors
    ///
    /// Returns [`TradeError`] without mutating villager state when the
    /// trade cannot complete.
    pub fn execute_trade_with_inventory<H, C, G>(
        &mut self,
        offer_index: usize,
        mut has: H,
        mut consume: C,
        mut give: G,
    ) -> Result<TradeItem, TradeError>
    where
        H: FnMut(&str, i32) -> bool,
        C: FnMut(&str, i32) -> bool,
        G: FnMut(&'static str, i32) -> bool,
    {
        let offer = self
            .offers
            .get(offer_index)
            .ok_or(TradeError::NoSuchOffer)?;
        if !offer.is_available() {
            return Err(TradeError::OfferExhausted);
        }
        let buy_a = offer.buy_a.clone();
        let buy_b = offer.buy_b.clone();
        let reward = offer.sell.clone();

        // Combined requirement when both inputs name the same item, so
        // two individually-satisfiable checks cannot overdraw one stack.
        let (need_a, need_b) = match (
            &buy_b,
            buy_a.item_name == buy_b.as_ref().map_or("", |b| b.item_name),
        ) {
            (Some(b), true) => ((buy_a.item_name, buy_a.count + b.count), None),
            _ => (
                (buy_a.item_name, buy_a.count),
                buy_b.as_ref().map(|b| (b.item_name, b.count)),
            ),
        };
        if !has(need_a.0, need_a.1) || need_b.is_some_and(|(item, count)| !has(item, count)) {
            return Err(TradeError::InsufficientItems);
        }

        let mut consumed_b = false;
        if !consume(need_a.0, need_a.1) {
            return Err(TradeError::InsufficientItems);
        }
        if let Some((item, count)) = need_b {
            if consume(item, count) {
                consumed_b = true;
            } else {
                let _ = give(need_a.0, need_a.1);
                return Err(TradeError::InsufficientItems);
            }
        }
        if !give(reward.item_name, reward.count) {
            let _ = give(need_a.0, need_a.1);
            if consumed_b {
                let (item, count) = need_b.expect("consumed_b implies a second input");
                let _ = give(item, count);
            }
            return Err(TradeError::InventoryFull);
        }

        // Villager-side state advances only after the item exchange
        // succeeded, so a failed trade never consumes an offer use.
        self.execute_trade(offer_index)
            .ok_or(TradeError::OfferExhausted)
    }

    /// Claims the workstation named by `block_name`: sets the profession
    /// and rebuilds the offer list for the current level (XP and level
    /// are preserved). Returns `false` if the block is not a workstation.
    /// Claiming the already-held profession is a no-op returning `true`.
    pub fn claim_workstation(&mut self, block_name: &str) -> bool {
        let Some(profession) = VillagerProfession::from_workstation_block(block_name) else {
            return false;
        };
        if profession == self.profession {
            return true;
        }
        self.profession = profession;
        self.offers.clear();
        for tier in 1..=self.level.max(1) {
            self.unlock_tier_offers(tier);
        }
        self.restocks_today = 0;
        self.restock_day = -1;
        true
    }

    /// Attempts a restock at world `day_time`: only during the work
    /// schedule window, only at a claimed workstation, at most
    /// [`MAX_RESTOCKS_PER_DAY`] per day. Returns `true` if restocked.
    pub fn try_restock(&mut self, day_time: i64, at_workstation: bool) -> bool {
        let day = day_time.div_euclid(24_000);
        if day != self.restock_day {
            self.restock_day = day;
            self.restocks_today = 0;
        }
        if self.profession == VillagerProfession::Unemployed
            || !at_workstation
            || VillagerSchedule::for_day_time(day_time) != VillagerSchedule::Work
            || self.restocks_today >= MAX_RESTOCKS_PER_DAY
        {
            return false;
        }
        self.restock();
        self.restocks_today += 1;
        true
    }

    /// Restocks all offers (`uses = 0`), regardless of schedule/workstation.
    pub fn restock(&mut self) {
        for offer in &mut self.offers {
            offer.uses = 0;
        }
    }

    fn unlock_tier_offers(&mut self, tier: u8) {
        if let Some(offer) = offer_table(self.profession, tier) {
            self.offers.push(offer);
        }
    }

    /// Serialises this merchant to an NBT compound for the existing
    /// entity persistence path (`entities/*.mca` records are compound
    /// maps in `gameplay::entity`). Keys are `rad_`-prefixed so they can
    /// be merged into (or read back from) a mob entity compound without
    /// colliding with vanilla villager fields.
    #[must_use]
    pub fn to_nbt_compound(&self) -> BTreeMap<String, NbtTag> {
        let mut map = BTreeMap::new();
        map.insert(
            "rad_profession".to_owned(),
            NbtTag::String(self.profession.resource_name().to_owned()),
        );
        map.insert("rad_level".to_owned(), NbtTag::Byte(self.level as i8));
        map.insert("rad_xp".to_owned(), NbtTag::Int(self.xp));
        map.insert(
            "rad_restocks_today".to_owned(),
            NbtTag::Byte(self.restocks_today as i8),
        );
        map.insert("rad_restock_day".to_owned(), NbtTag::Long(self.restock_day));
        let offers: Vec<NbtTag> = self
            .offers
            .iter()
            .map(|offer| {
                let mut omap = BTreeMap::new();
                omap.insert(
                    "buy_a_item".to_owned(),
                    NbtTag::String(offer.buy_a.item_name.to_owned()),
                );
                omap.insert("buy_a_count".to_owned(), NbtTag::Int(offer.buy_a.count));
                if let Some(buy_b) = &offer.buy_b {
                    omap.insert(
                        "buy_b_item".to_owned(),
                        NbtTag::String(buy_b.item_name.to_owned()),
                    );
                    omap.insert("buy_b_count".to_owned(), NbtTag::Int(buy_b.count));
                }
                omap.insert(
                    "sell_item".to_owned(),
                    NbtTag::String(offer.sell.item_name.to_owned()),
                );
                omap.insert("sell_count".to_owned(), NbtTag::Int(offer.sell.count));
                omap.insert("uses".to_owned(), NbtTag::Int(offer.uses));
                omap.insert("max_uses".to_owned(), NbtTag::Int(offer.max_uses));
                omap.insert("villager_xp".to_owned(), NbtTag::Int(offer.villager_xp));
                NbtTag::Compound(omap)
            })
            .collect();
        map.insert("rad_offers".to_owned(), NbtTag::List(offers));
        map
    }

    /// Reads a merchant back from a compound produced by
    /// [`Self::to_nbt_compound`]. Returns `None` on missing/malformed
    /// profession or offer entries (callers fall back to defaults rather
    /// than panicking on untrusted stored data).
    #[must_use]
    pub fn from_nbt_compound(map: &BTreeMap<String, NbtTag>) -> Option<Self> {
        let profession_name = match map.get("rad_profession") {
            Some(NbtTag::String(s)) => s.as_str(),
            _ => return None,
        };
        let profession = VillagerProfession::from_resource_name(profession_name)?;
        let level = match map.get("rad_level") {
            Some(NbtTag::Byte(v)) => (*v).clamp(1, 5) as u8,
            _ => 1,
        };
        let xp = match map.get("rad_xp") {
            Some(NbtTag::Int(v)) => *v,
            _ => 0,
        };
        let restocks_today = match map.get("rad_restocks_today") {
            Some(NbtTag::Byte(v)) => (*v).max(0) as u8,
            _ => 0,
        };
        let restock_day = match map.get("rad_restock_day") {
            Some(NbtTag::Long(v)) => *v,
            _ => -1,
        };
        let mut offers = Vec::new();
        if let Some(NbtTag::List(list)) = map.get("rad_offers") {
            for entry in list {
                let NbtTag::Compound(omap) = entry else {
                    return None;
                };
                let text = |key: &str| match omap.get(key) {
                    Some(NbtTag::String(s)) => Some(s.clone()),
                    _ => None,
                };
                let int = |key: &str| match omap.get(key) {
                    Some(NbtTag::Int(v)) => Some(*v),
                    _ => None,
                };
                // Item names round-trip through `&'static str` offer
                // tables in practice; leak-free interning is out of
                // scope here, so names are matched back to the static
                // table entry by (name, count) identity.
                let buy_a_name = text("buy_a_item")?;
                let buy_b_name = text("buy_b_item");
                let sell_name = text("sell_item")?;
                let buy_a_count = int("buy_a_count")?;
                let buy_b_count = int("buy_b_count").unwrap_or(0);
                let sell_count = int("sell_count")?;
                let table_offer = (1..=5).find_map(|tier| {
                    offer_table(profession, tier).filter(|candidate| {
                        candidate.buy_a.item_name == buy_a_name
                            && candidate.buy_a.count == buy_a_count
                            && candidate.sell.item_name == sell_name
                            && candidate.sell.count == sell_count
                            && match (&candidate.buy_b, &buy_b_name) {
                                (Some(b), Some(name)) => {
                                    b.item_name == *name && b.count == buy_b_count
                                }
                                (None, None) => true,
                                _ => false,
                            }
                    })
                })?;
                let mut offer = table_offer;
                offer.uses = int("uses")?;
                offer.max_uses = int("max_uses")?;
                offer.villager_xp = int("villager_xp")?;
                offers.push(offer);
            }
        }
        Some(Self {
            profession,
            level,
            xp,
            offers,
            restocks_today,
            restock_day,
        })
    }
}

/// Why an inventory-checked trade did not complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeError {
    /// No offer at the requested index.
    NoSuchOffer,
    /// Offer is exhausted (needs a restock).
    OfferExhausted,
    /// Player cannot pay the offer inputs.
    InsufficientItems,
    /// Player inventory cannot accept the reward; payment was refunded.
    InventoryFull,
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

/// Iron-golem village rule (merged from the former `world::villagers`):
/// a golem may spawn when at least 3 villagers are gossiping and no
/// golem is already nearby.
#[must_use]
pub const fn should_spawn_iron_golem(gossiping_villagers: usize, nearby_golems: usize) -> bool {
    gossiping_villagers >= 3 && nearby_golems == 0
}

/// Outcome of a raid wave transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaidOutcome {
    /// Raid continues in the current wave.
    Ongoing,
    /// Advanced to the given wave.
    NextWave(u8),
    /// Raid won; Hero of the Village granted.
    VictoryHeroOfTheVillage,
}

/// Minimal raid wave tracker (merged from the former `world::villagers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaidState {
    /// Current wave (1-based).
    pub wave: u8,
    /// Final wave.
    pub max_waves: u8,
    /// Raiders left in the current wave.
    pub raiders_remaining: u32,
}

impl RaidState {
    /// Starts a raid from a Bad Omen level.
    #[must_use]
    pub const fn start_from_bad_omen(bad_omen_level: u8) -> Self {
        let max_waves = if bad_omen_level >= 2 { 5 } else { 3 };
        Self {
            wave: 1,
            max_waves,
            raiders_remaining: 4,
        }
    }

    /// Records one raider death and reports the wave outcome.
    pub fn on_raider_killed(&mut self) -> RaidOutcome {
        self.raiders_remaining = self.raiders_remaining.saturating_sub(1);
        if self.raiders_remaining > 0 {
            return RaidOutcome::Ongoing;
        }
        if self.wave >= self.max_waves {
            return RaidOutcome::VictoryHeroOfTheVillage;
        }
        self.wave += 1;
        self.raiders_remaining = 4 + u32::from(self.wave);
        RaidOutcome::NextWave(self.wave)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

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

    #[test]
    fn offer_tables_are_deterministic_for_every_profession_and_tier() {
        for profession in [
            VillagerProfession::Farmer,
            VillagerProfession::Librarian,
            VillagerProfession::Toolsmith,
            VillagerProfession::Cleric,
            VillagerProfession::Mason,
            VillagerProfession::Fletcher,
            VillagerProfession::Armorer,
            VillagerProfession::Butcher,
            VillagerProfession::Cartographer,
            VillagerProfession::Leatherworker,
            VillagerProfession::Shepherd,
            VillagerProfession::Weaponsmith,
            VillagerProfession::Fisherman,
        ] {
            for tier in 1..=5 {
                let first = offer_table(profession, tier).expect("employed tiers have offers");
                let second = offer_table(profession, tier).expect("employed tiers have offers");
                assert_eq!(first, second, "offer table must be deterministic");
                assert!(first.buy_a.count > 0 && first.sell.count > 0);
                assert!(first.max_uses > 0 && first.villager_xp > 0);
            }
        }
        assert!(offer_table(VillagerProfession::Unemployed, 1).is_none());
        assert!(offer_table(VillagerProfession::Farmer, 0).is_none());
        assert!(offer_table(VillagerProfession::Farmer, 6).is_none());
    }

    #[test]
    fn workstation_claim_schedule_and_restock_gating() {
        // Former world::villagers behaviour, now on the canonical type.
        assert_eq!(VillagerSchedule::for_day_time(3000), VillagerSchedule::Work);
        assert_eq!(
            VillagerSchedule::for_day_time(9500),
            VillagerSchedule::Gossip
        );
        assert_eq!(
            VillagerSchedule::for_day_time(15000),
            VillagerSchedule::Sleep
        );

        let mut villager = VillagerMerchant::new(VillagerProfession::Unemployed);
        assert!(villager.offers.is_empty());
        assert!(villager.claim_workstation("minecraft:composter"));
        assert_eq!(villager.profession, VillagerProfession::Farmer);
        assert_eq!(villager.offers.len(), 1);
        assert!(!villager.claim_workstation("minecraft:dirt"));

        // Exhaust the offer, then restock is gated by schedule+workstation.
        for _ in 0..16 {
            assert!(villager.execute_trade(0).is_some());
        }
        assert!(villager.execute_trade(0).is_none());
        assert!(
            !villager.try_restock(3_000, false),
            "needs workstation proximity"
        );
        assert!(!villager.try_restock(15_000, true), "needs the work window");
        assert!(villager.try_restock(3_000, true));
        assert!(villager.execute_trade(0).is_some());

        // At most two restocks per day; the next day resets the allowance.
        assert!(villager.try_restock(4_000, true));
        assert!(!villager.try_restock(5_000, true));
        let next_day = 24_000 + 3_000;
        assert!(villager.try_restock(next_day, true));
    }

    #[test]
    fn iron_golem_spawn_and_bad_omen_raid_waves() {
        assert!(should_spawn_iron_golem(3, 0));
        assert!(!should_spawn_iron_golem(3, 1));

        let mut raid = RaidState::start_from_bad_omen(1);
        for _ in 0..3 {
            assert_eq!(raid.on_raider_killed(), RaidOutcome::Ongoing);
        }
        assert_eq!(raid.on_raider_killed(), RaidOutcome::NextWave(2));
    }

    #[test]
    fn inventory_checked_trade_conserves_items() {
        // In-memory mock inventory keyed by item resource name.
        struct MockInventory {
            items: HashMap<&'static str, i32>,
            capacity_full: bool,
        }
        impl MockInventory {
            fn has(&self, item: &str, count: i32) -> bool {
                self.items.get(item).copied().unwrap_or(0) >= count
            }
            fn consume(&mut self, item: &str, count: i32) -> bool {
                if !self.has(item, count) {
                    return false;
                }
                *self.items.get_mut(item).expect("checked present") -= count;
                true
            }
            fn give(&mut self, item: &'static str, count: i32) -> bool {
                // Models an inventory with no room for a *new* emerald
                // stack, while refunds into the just-vacated wheat slot
                // still succeed (the contract `give` must honour).
                if self.capacity_full && item == "minecraft:emerald" {
                    return false;
                }
                *self.items.entry(item).or_default() += count;
                true
            }
            fn total(&self) -> i32 {
                self.items.values().sum()
            }
        }

        // Happy path: 20 wheat -> 1 emerald, villager XP/uses advance.
        // RefCell lets the three inventory callbacks share one mock.
        let mut farmer = VillagerMerchant::new(VillagerProfession::Farmer);
        let inv = std::cell::RefCell::new(MockInventory {
            items: HashMap::from([("minecraft:wheat", 20)]),
            capacity_full: false,
        });
        let reward = farmer
            .execute_trade_with_inventory(
                0,
                |item, count| inv.borrow().has(item, count),
                |item, count| inv.borrow_mut().consume(item, count),
                |item, count| inv.borrow_mut().give(item, count),
            )
            .expect("paid trade succeeds");
        assert_eq!(reward.item_name, "minecraft:emerald");
        assert_eq!(
            inv.borrow()
                .items
                .get("minecraft:wheat")
                .copied()
                .unwrap_or(0),
            0
        );
        assert_eq!(
            inv.borrow()
                .items
                .get("minecraft:emerald")
                .copied()
                .unwrap_or(0),
            1
        );
        assert_eq!(farmer.offers[0].uses, 1);
        assert_eq!(farmer.xp, 2);

        // Insufficient payment: nothing moves, no use consumed.
        let before: HashMap<_, _> = inv.borrow().items.iter().map(|(k, v)| (*k, *v)).collect();
        let err = farmer.execute_trade_with_inventory(
            0,
            |item, count| inv.borrow().has(item, count),
            |item, count| inv.borrow_mut().consume(item, count),
            |item, count| inv.borrow_mut().give(item, count),
        );
        assert_eq!(err, Err(TradeError::InsufficientItems));
        assert_eq!(inv.borrow().items, before);
        assert_eq!(farmer.offers[0].uses, 1);

        // Full inventory: payment is refunded, item totals conserved.
        inv.borrow_mut().items.insert("minecraft:wheat", 20);
        inv.borrow_mut().capacity_full = true;
        let total_before = inv.borrow().total();
        let err = farmer.execute_trade_with_inventory(
            0,
            |item, count| inv.borrow().has(item, count),
            |item, count| inv.borrow_mut().consume(item, count),
            |item, count| inv.borrow_mut().give(item, count),
        );
        assert_eq!(err, Err(TradeError::InventoryFull));
        assert_eq!(
            inv.borrow().total(),
            total_before,
            "failed trade must conserve items"
        );
        assert_eq!(
            farmer.offers[0].uses, 1,
            "failed trade must not consume a use"
        );
    }

    #[test]
    fn merchant_nbt_persistence_roundtrip() {
        let mut librarian = VillagerMerchant::new(VillagerProfession::Librarian);
        // Trade past the tier-1 cap so uses>0 and a tier-2 offer exists.
        for _ in 0..7 {
            assert!(librarian.execute_trade(0).is_some());
        }
        assert!(librarian.try_restock(3_000, true));
        assert!(librarian.execute_trade(0).is_some());

        let stored = librarian.to_nbt_compound();
        let restored = VillagerMerchant::from_nbt_compound(&stored).expect("roundtrip parses");
        assert_eq!(restored, librarian);

        // Garbage input is rejected, not panicked on.
        assert!(VillagerMerchant::from_nbt_compound(&BTreeMap::new()).is_none());
        let mut bogus = stored.clone();
        bogus.insert(
            "rad_profession".to_owned(),
            NbtTag::String("minecraft:not_a_profession".to_owned()),
        );
        assert!(VillagerMerchant::from_nbt_compound(&bogus).is_none());
    }
}
