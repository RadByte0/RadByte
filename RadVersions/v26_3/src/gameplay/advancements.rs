//! Player advancement tracking and `/advancement` command support.

use std::collections::BTreeSet;

/// Core vanilla progression advancements.
pub const CORE_ADVANCEMENTS: &[&str] = &[
    "minecraft:story/root",
    "minecraft:story/mine_stone",
    "minecraft:story/upgrade_tools",
    "minecraft:story/smelt_iron",
    "minecraft:story/enter_the_nether",
    "minecraft:story/enter_the_end",
    "minecraft:end/kill_dragon",
];

/// Tracks granted advancements for a single player.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdvancementTracker {
    granted: BTreeSet<String>,
}

impl AdvancementTracker {
    /// Grants `advancement`. Returns `true` if it was newly granted.
    pub fn grant(&mut self, advancement: &str) -> bool {
        let key = advancement.trim();
        if key.is_empty() {
            return false;
        }
        self.granted.insert(key.to_owned())
    }

    /// Grants all [`CORE_ADVANCEMENTS`], returning how many were newly granted.
    pub fn grant_all(&mut self) -> usize {
        CORE_ADVANCEMENTS.iter().filter(|id| self.grant(id)).count()
    }

    /// Revokes `advancement`. Returns `true` if it was previously granted.
    pub fn revoke(&mut self, advancement: &str) -> bool {
        self.granted.remove(advancement.trim())
    }

    /// Revokes all granted advancements, returning how many were removed.
    pub fn revoke_all(&mut self) -> usize {
        let count = self.granted.len();
        self.granted.clear();
        count
    }

    /// Returns `true` if `advancement` has been granted.
    #[must_use]
    pub fn is_granted(&self, advancement: &str) -> bool {
        self.granted.contains(advancement.trim())
    }

    /// Returns the total number of granted advancements.
    #[must_use]
    pub fn granted_count(&self) -> usize {
        self.granted.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advancement_grant_revoke_and_grant_all_work() {
        let mut tracker = AdvancementTracker::default();
        assert!(tracker.grant("minecraft:story/root"));
        assert!(!tracker.grant("minecraft:story/root"));
        assert!(tracker.is_granted("minecraft:story/root"));

        assert_eq!(tracker.grant_all(), CORE_ADVANCEMENTS.len() - 1);
        assert!(tracker.is_granted("minecraft:end/kill_dragon"));

        assert!(tracker.revoke("minecraft:end/kill_dragon"));
        assert!(!tracker.is_granted("minecraft:end/kill_dragon"));
        assert_eq!(tracker.revoke_all(), CORE_ADVANCEMENTS.len() - 1);
        assert_eq!(tracker.granted_count(), 0);
    }
}
