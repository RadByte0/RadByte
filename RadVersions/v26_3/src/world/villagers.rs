//! Deprecated shim — villager logic now lives in the single canonical
//! implementation at `crate::gameplay::villager` (spec §4.7 dedupe).
//!
//! This module formerly held a duplicate villager model
//! (`VillagerState`/`VillagerTrade`, 13 professions, workstation claim for
//! a single hardcoded trade) that competed with
//! `gameplay::villager::VillagerMerchant` (the type actually stored in
//! `ServerState.villagers`). Its unique pieces — the workstation→
//! profession table, daily schedule, level thresholds, iron-golem rule,
//! and raid tracker — were merged into the gameplay module, and this
//! file now only re-exports those types under their historical paths so
//! existing callers (e.g. `net::tick` reading
//! `VillagerSchedule::for_day_time`) keep compiling. The old
//! `VillagerState`/`VillagerTrade` field shapes are gone: use
//! [`VillagerMerchant`] / [`MerchantOffer`] from gameplay instead.
//! Do not add logic here.

pub use crate::gameplay::villager::{
    MerchantOffer as VillagerTrade, RaidOutcome, RaidState, VillagerLevel, VillagerProfession,
    VillagerSchedule, should_spawn_iron_golem,
};

/// Historical alias for the canonical villager merchant state.
pub type VillagerState = crate::gameplay::villager::VillagerMerchant;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_schedule_matches_canonical_implementation() {
        assert_eq!(VillagerSchedule::for_day_time(3000), VillagerSchedule::Work);
        assert_eq!(
            VillagerSchedule::for_day_time(9500),
            VillagerSchedule::Gossip
        );
        assert_eq!(
            VillagerSchedule::for_day_time(15000),
            VillagerSchedule::Sleep
        );
    }

    #[test]
    fn shim_workstation_claim_delegates_to_gameplay() {
        let mut v = VillagerState::new(VillagerProfession::Unemployed);
        assert!(v.claim_workstation("minecraft:composter"));
        assert_eq!(v.profession, VillagerProfession::Farmer);
        assert!(v.execute_trade(0).is_some());
        assert_eq!(VillagerLevel::from_xp(250), VillagerLevel::Master);
        v.restock();
        assert_eq!(v.offers[0].uses, 0);
    }

    #[test]
    fn shim_iron_golem_spawn_and_bad_omen_raid_waves() {
        assert!(should_spawn_iron_golem(3, 0));
        assert!(!should_spawn_iron_golem(3, 1));

        let mut raid = RaidState::start_from_bad_omen(1);
        for _ in 0..3 {
            assert_eq!(raid.on_raider_killed(), RaidOutcome::Ongoing);
        }
        assert_eq!(raid.on_raider_killed(), RaidOutcome::NextWave(2));
    }
}
