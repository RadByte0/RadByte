//! Vanilla villagers: professions, daily schedules, trading, Iron Golem spawning, and raids.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VillagerProfession {
    Unemployed,
    Farmer,
    Librarian,
    Toolsmith,
    Fletcher,
    Armorer,
    Butcher,
    Cartographer,
    Cleric,
    Leatherworker,
    Shepherd,
    Mason,
    Weaponsmith,
    Fisherman,
}

impl VillagerProfession {
    #[must_use]
    pub fn from_workstation_block(name: &str) -> Option<Self> {
        let bare = name.strip_prefix("minecraft:").unwrap_or(name);
        match bare {
            "composter" => Some(Self::Farmer),
            "lectern" => Some(Self::Librarian),
            "smithing_table" => Some(Self::Toolsmith),
            "fletching_table" => Some(Self::Fletcher),
            "blast_furnace" => Some(Self::Armorer),
            "smoker" => Some(Self::Butcher),
            "cartography_table" => Some(Self::Cartographer),
            "brewing_stand" => Some(Self::Cleric),
            "cauldron" => Some(Self::Leatherworker),
            "loom" => Some(Self::Shepherd),
            "stonecutter" => Some(Self::Mason),
            "grindstone" => Some(Self::Weaponsmith),
            "barrel" => Some(Self::Fisherman),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VillagerSchedule {
    Work,
    Gossip,
    Sleep,
    Wander,
}

impl VillagerSchedule {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VillagerLevel {
    Novice = 1,
    Apprentice = 2,
    Journeyman = 3,
    Expert = 4,
    Master = 5,
}

impl VillagerLevel {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VillagerTrade {
    pub input_item: &'static str,
    pub input_count: u8,
    pub output_item: &'static str,
    pub output_count: u8,
    pub uses: u32,
    pub max_uses: u32,
    pub xp_reward: u32,
}

#[derive(Debug, Clone)]
pub struct VillagerState {
    pub profession: VillagerProfession,
    pub xp: u32,
    pub trades: Vec<VillagerTrade>,
}

impl Default for VillagerState {
    fn default() -> Self {
        Self {
            profession: VillagerProfession::Unemployed,
            xp: 0,
            trades: Vec::new(),
        }
    }
}

impl VillagerState {
    pub fn claim_workstation(&mut self, block_name: &str) -> bool {
        if let Some(prof) = VillagerProfession::from_workstation_block(block_name) {
            self.profession = prof;
            if self.trades.is_empty() {
                self.trades.push(VillagerTrade {
                    input_item: "minecraft:emerald",
                    input_count: 1,
                    output_item: "minecraft:bread",
                    output_count: 6,
                    uses: 0,
                    max_uses: 16,
                    xp_reward: 2,
                });
            }
            true
        } else {
            false
        }
    }

    pub fn execute_trade(&mut self, idx: usize) -> bool {
        let Some(trade) = self.trades.get_mut(idx) else {
            return false;
        };
        if trade.uses >= trade.max_uses {
            return false;
        }
        trade.uses += 1;
        self.xp = self.xp.saturating_add(trade.xp_reward);
        true
    }

    pub fn restock_all(&mut self) {
        for trade in &mut self.trades {
            trade.uses = 0;
        }
    }
}

#[must_use]
pub const fn should_spawn_iron_golem(gossiping_villagers: usize, nearby_golems: usize) -> bool {
    gossiping_villagers >= 3 && nearby_golems == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaidOutcome {
    Ongoing,
    NextWave(u8),
    VictoryHeroOfTheVillage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaidState {
    pub wave: u8,
    pub max_waves: u8,
    pub raiders_remaining: u32,
}

impl RaidState {
    #[must_use]
    pub const fn start_from_bad_omen(bad_omen_level: u8) -> Self {
        let max_waves = if bad_omen_level >= 2 { 5 } else { 3 };
        Self {
            wave: 1,
            max_waves,
            raiders_remaining: 4,
        }
    }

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

    #[test]
    fn villager_workstation_schedule_trading_level_and_restock() {
        assert_eq!(VillagerSchedule::for_day_time(3000), VillagerSchedule::Work);
        assert_eq!(
            VillagerSchedule::for_day_time(9500),
            VillagerSchedule::Gossip
        );
        assert_eq!(
            VillagerSchedule::for_day_time(15000),
            VillagerSchedule::Sleep
        );

        let mut v = VillagerState::default();
        assert!(v.claim_workstation("minecraft:composter"));
        assert_eq!(v.profession, VillagerProfession::Farmer);
        assert!(v.execute_trade(0));
        assert_eq!(VillagerLevel::from_xp(250), VillagerLevel::Master);
        v.restock_all();
        assert_eq!(v.trades[0].uses, 0);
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
}
