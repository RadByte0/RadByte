//! PARKED (Wave 14-15 Agent 4 ownership decision): this module formerly held
//! a parallel, unwired boss model (`EnderDragonState` / `WitherState`).
//! It had **no callers** outside its own tests, while
//! [`crate::gameplay::vehicles_bosses::BossState`] was already wired into
//! `ServerState.bosses` and the `/summon` command. Per spec §4.8 (one
//! authoritative boss module, ticked from `net/tick.rs`), that logic —
//! crystal healing, Wither charge/armour, beacon tiers, defeat XP — now
//! lives in `vehicles_bosses.rs`, and this file is only a compatibility
//! shim re-exporting it. Do not add new boss logic here.

pub use crate::gameplay::vehicles_bosses::{
    BossKind, BossState, BossTickOutcome, EnderDragonPhase, beacon_effect_duration_ticks,
    beacon_range_for_tier, is_beacon_base_block, is_wither_spawn_structure,
};

/// Legacy name for the dragon half of [`BossState`] (unified model).
pub type EnderDragonState = BossState;
/// Legacy name for the Wither half of [`BossState`] (unified model).
pub type WitherState = BossState;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parked_shim_exposes_authoritative_boss_model() {
        let dragon = crate::gameplay::vehicles_bosses::BossState::new(
            BossKind::EnderDragon,
            crate::world::worldgen::DimensionId::End,
        );
        assert_eq!(dragon.defeat_xp(), 12_000);
        assert!(is_beacon_base_block("minecraft:netherite_block"));
        assert!((beacon_range_for_tier(4) - 50.0).abs() < 1e-9);
        assert_eq!(beacon_effect_duration_ticks(4), 340);
    }
}
