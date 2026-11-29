//! Server-authoritative Scoreboard objectives, scores, and display slots.

use std::collections::BTreeMap;

/// Supported scoreboard display slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DisplaySlot {
    /// Player list (`tab`) slot (`0`).
    List,
    /// Right-hand sidebar slot (`1`).
    Sidebar,
    /// Below-nametag slot (`2`).
    BelowName,
}

impl DisplaySlot {
    /// Parses a vanilla display slot name (`list`, `sidebar`, `below_name` / `belowName`).
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "list" => Some(Self::List),
            "sidebar" => Some(Self::Sidebar),
            "below_name" | "belowname" => Some(Self::BelowName),
            _ => None,
        }
    }

    /// Returns the canonical slot name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Sidebar => "sidebar",
            Self::BelowName => "below_name",
        }
    }
}

/// A single scoreboard objective and its tracked holder scores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreboardObjective {
    /// Internal objective identifier.
    pub name: String,
    /// Criteria string (e.g. `"dummy"`, `"deathCount"`, `"playerKillCount"`).
    pub criteria: String,
    /// Human-readable display title.
    pub display_name: String,
    /// Holder name -> integer score.
    pub scores: BTreeMap<String, i32>,
}

/// Server-wide scoreboard state.
#[derive(Debug, Clone, Default)]
pub struct ScoreboardState {
    objectives: BTreeMap<String, ScoreboardObjective>,
    displays: BTreeMap<DisplaySlot, String>,
}

impl ScoreboardState {
    /// Adds a new objective. Returns `false` if an objective with `name` already exists or `name` is invalid.
    pub fn add_objective(
        &mut self,
        name: &str,
        criteria: &str,
        display_name: Option<&str>,
    ) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 64 || self.objectives.contains_key(trimmed) {
            return false;
        }
        let disp = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(trimmed);
        self.objectives.insert(
            trimmed.to_owned(),
            ScoreboardObjective {
                name: trimmed.to_owned(),
                criteria: criteria.trim().to_owned(),
                display_name: disp.to_owned(),
                scores: BTreeMap::new(),
            },
        );
        true
    }

    /// Removes an objective and clears any display slots pointing to it.
    pub fn remove_objective(&mut self, name: &str) -> bool {
        let removed = self.objectives.remove(name.trim()).is_some();
        if removed {
            self.displays.retain(|_, obj| obj != name.trim());
        }
        removed
    }

    /// Assigns or clears (`objective == None`) a display slot. Returns `false` if `objective` does not exist.
    pub fn set_display(&mut self, slot: DisplaySlot, objective: Option<&str>) -> bool {
        match objective {
            None => {
                self.displays.remove(&slot);
                true
            }
            Some(name) => {
                let key = name.trim();
                if !self.objectives.contains_key(key) {
                    return false;
                }
                self.displays.insert(slot, key.to_owned());
                true
            }
        }
    }

    /// Returns the objective assigned to `slot`, if any.
    #[must_use]
    pub fn display_objective(&self, slot: DisplaySlot) -> Option<&ScoreboardObjective> {
        self.displays
            .get(&slot)
            .and_then(|name| self.objectives.get(name))
    }

    /// Lists all registered objectives.
    #[must_use]
    pub fn list_objectives(&self) -> Vec<&ScoreboardObjective> {
        self.objectives.values().collect()
    }

    /// Sets `holder`'s score in `objective`. Returns `false` if `objective` does not exist.
    pub fn set_score(&mut self, objective: &str, holder: &str, value: i32) -> bool {
        let Some(obj) = self.objectives.get_mut(objective.trim()) else {
            return false;
        };
        obj.scores.insert(holder.trim().to_owned(), value);
        true
    }

    /// Adds `delta` to `holder`'s score in `objective` (initializing at `0` if absent).
    pub fn add_score(&mut self, objective: &str, holder: &str, delta: i32) -> Option<i32> {
        let obj = self.objectives.get_mut(objective.trim())?;
        let entry = obj.scores.entry(holder.trim().to_owned()).or_insert(0);
        *entry = entry.saturating_add(delta);
        Some(*entry)
    }

    /// Returns `holder`'s score in `objective`.
    #[must_use]
    pub fn get_score(&self, objective: &str, holder: &str) -> Option<i32> {
        self.objectives
            .get(objective.trim())
            .and_then(|obj| obj.scores.get(holder.trim()).copied())
    }

    /// Resets `holder`'s score in `objective` (or across all objectives if `objective == None`).
    pub fn reset_score(&mut self, objective: Option<&str>, holder: &str) -> usize {
        let key = holder.trim();
        match objective {
            Some(name) => usize::from(
                self.objectives
                    .get_mut(name.trim())
                    .is_some_and(|obj| obj.scores.remove(key).is_some()),
            ),
            None => {
                let mut removed = 0;
                for obj in self.objectives.values_mut() {
                    if obj.scores.remove(key).is_some() {
                        removed += 1;
                    }
                }
                removed
            }
        }
    }

    /// Increments all objectives matching `criteria` for `holder` by `delta`.
    pub fn increment_criteria(&mut self, criteria: &str, holder: &str, delta: i32) {
        let key = holder.trim().to_owned();
        for obj in self.objectives.values_mut() {
            if obj.criteria.eq_ignore_ascii_case(criteria) {
                let entry = obj.scores.entry(key.clone()).or_insert(0);
                *entry = entry.saturating_add(delta);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoreboard_objectives_scores_display_and_criteria_work() {
        let mut sb = ScoreboardState::default();
        assert!(sb.add_objective("kills", "playerKillCount", Some("Player Kills")));
        assert!(!sb.add_objective("kills", "dummy", None));

        assert!(sb.set_display(DisplaySlot::Sidebar, Some("kills")));
        assert_eq!(
            sb.display_objective(DisplaySlot::Sidebar)
                .map(|o| o.display_name.as_str()),
            Some("Player Kills")
        );

        assert!(sb.set_score("kills", "Steve", 3));
        assert_eq!(sb.add_score("kills", "Steve", 2), Some(5));
        sb.increment_criteria("playerKillCount", "Steve", 1);
        assert_eq!(sb.get_score("kills", "Steve"), Some(6));

        assert_eq!(sb.reset_score(Some("kills"), "Steve"), 1);
        assert_eq!(sb.get_score("kills", "Steve"), None);

        assert!(sb.remove_objective("kills"));
        assert!(sb.display_objective(DisplaySlot::Sidebar).is_none());
    }
}
