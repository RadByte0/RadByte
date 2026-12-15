//! Player advancement tracking: criteria evaluation, a datapack-driven
//! registry subset, and per-player progress that persists via playerdata.
//!
//! Vanilla datapack JSON (`data/<ns>/advancement/**.json`) is loaded when
//! present under a datapack directory; the 26.3 jar in this repo ships no
//! extracted datapack (`versions/26.3/` contains only `server-26.3.jar`),
//! so [`AdvancementRegistry::built_in`] — a curated subset covering the
//! criteria kinds this server can observe — is the fallback. Loaded JSON
//! is parsed for `parent`, criterion keys, and `rewards.experience` only;
//! unknown criterion triggers map to [`Criterion::Unsupported`] and never
//! complete, which keeps the loader honest instead of fabricating grants.

use std::collections::{BTreeMap, BTreeSet};

use crate::world::worldgen::DimensionId;

/// Core vanilla progression advancements (legacy constant, kept for callers).
pub const CORE_ADVANCEMENTS: &[&str] = &[
    "minecraft:story/root",
    "minecraft:story/mine_stone",
    "minecraft:story/upgrade_tools",
    "minecraft:story/smelt_iron",
    "minecraft:story/enter_the_nether",
    "minecraft:story/enter_the_end",
    "minecraft:end/kill_dragon",
];

/// A single observable event evaluated against advancement criteria.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvancementEvent {
    /// Player obtained an item (pickup / inventory change) by resource name.
    InventoryItem(String),
    /// Player placed a block by resource name.
    BlockPlaced(String),
    /// Player broke a block by resource name.
    BlockBroken(String),
    /// Player killed an entity by resource name (e.g. `minecraft:zombie`).
    KillEntity(String),
    /// Player slept in a bed.
    Slept,
    /// Player travelled to a dimension.
    DimensionTravel(DimensionId),
}

/// One criterion of an advancement definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Criterion {
    /// `minecraft:inventory_changed` for a specific item.
    InventoryItem(String),
    /// `minecraft:placed_block` for a specific block.
    BlockPlaced(String),
    /// `minecraft:break_block` / mined-like criteria for a specific block.
    BlockBroken(String),
    /// `minecraft:player_killed_entity` for a specific entity type.
    KillEntity(String),
    /// `minecraft:slept_in_bed`.
    Slept,
    /// `minecraft:location` in a specific dimension (subset).
    Dimension(DimensionId),
    /// A trigger this subset does not evaluate; kept for load fidelity.
    Unsupported(String),
}

impl Criterion {
    /// Stable key used in persisted per-criterion progress.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::InventoryItem(item) => format!("inventory:{item}"),
            Self::BlockPlaced(block) => format!("placed:{block}"),
            Self::BlockBroken(block) => format!("broken:{block}"),
            Self::KillEntity(entity) => format!("kill:{entity}"),
            Self::Slept => "slept".to_owned(),
            Self::Dimension(dim) => format!("dimension:{}", dim.resource_name()),
            Self::Unsupported(name) => format!("unsupported:{name}"),
        }
    }

    fn matches(&self, event: &AdvancementEvent) -> bool {
        match (self, event) {
            (Self::InventoryItem(want), AdvancementEvent::InventoryItem(got)) => want == got,
            (Self::BlockPlaced(want), AdvancementEvent::BlockPlaced(got)) => want == got,
            (Self::BlockBroken(want), AdvancementEvent::BlockBroken(got)) => want == got,
            (Self::KillEntity(want), AdvancementEvent::KillEntity(got)) => want == got,
            (Self::Slept, AdvancementEvent::Slept) => true,
            (Self::Dimension(want), AdvancementEvent::DimensionTravel(got)) => want == got,
            _ => false,
        }
    }
}

/// One advancement definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancementDef {
    /// Namespaced advancement ID.
    pub id: String,
    /// Parent advancement ID, if any.
    pub parent: Option<String>,
    /// Criteria (all required — AND semantics for this subset).
    pub criteria: Vec<Criterion>,
    /// Experience reward granted on completion.
    pub reward_xp: u32,
}

/// A newly completed advancement (reward + chat trigger for the caller).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancementGrant {
    /// Advancement ID granted.
    pub id: String,
    /// Experience points to award the player.
    pub reward_xp: u32,
}

/// Advancement definitions, keyed by ID.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdvancementRegistry {
    defs: BTreeMap<String, AdvancementDef>,
}

fn def(id: &str, parent: Option<&str>, criteria: Vec<Criterion>, reward_xp: u32) -> AdvancementDef {
    AdvancementDef {
        id: id.to_owned(),
        parent: parent.map(ToOwned::to_owned),
        criteria,
        reward_xp,
    }
}

impl AdvancementRegistry {
    /// Curated built-in subset (fallback when no datapack data exists).
    #[must_use]
    pub fn built_in() -> Self {
        use Criterion as C;
        let mut registry = Self::default();
        for d in [
            def(
                "minecraft:story/root",
                None,
                vec![C::InventoryItem("minecraft:oak_log".into())],
                0,
            ),
            def(
                "minecraft:story/mine_stone",
                Some("minecraft:story/root"),
                vec![C::BlockBroken("minecraft:stone".into())],
                0,
            ),
            def(
                "minecraft:story/upgrade_tools",
                Some("minecraft:story/root"),
                vec![C::InventoryItem("minecraft:wooden_pickaxe".into())],
                0,
            ),
            def(
                "minecraft:story/smelt_iron",
                Some("minecraft:story/root"),
                vec![C::InventoryItem("minecraft:iron_ingot".into())],
                0,
            ),
            def(
                "minecraft:story/enter_the_nether",
                Some("minecraft:story/root"),
                vec![C::Dimension(DimensionId::Nether)],
                0,
            ),
            def(
                "minecraft:story/enter_the_end",
                Some("minecraft:story/root"),
                vec![C::Dimension(DimensionId::End)],
                0,
            ),
            def(
                "minecraft:husbandry/sleep_in_bed",
                Some("minecraft:story/root"),
                vec![C::Slept],
                5,
            ),
            def(
                "minecraft:adventure/kill_a_mob",
                Some("minecraft:story/root"),
                vec![C::KillEntity("minecraft:zombie".into())],
                0,
            ),
            def(
                "minecraft:end/kill_dragon",
                Some("minecraft:story/enter_the_end"),
                vec![C::KillEntity("minecraft:ender_dragon".into())],
                0,
            ),
            def(
                "minecraft:nether/kill_wither",
                Some("minecraft:story/enter_the_nether"),
                vec![C::KillEntity("minecraft:wither".into())],
                0,
            ),
        ] {
            registry.defs.insert(d.id.clone(), d);
        }
        registry
    }

    /// Loads advancement JSONs from `<dir>/.../advancement/*.json`
    /// (bounded: 512 files, 64 KiB each). Returns the built-in registry
    /// merged under any loaded definitions when nothing is found.
    #[must_use]
    pub fn load_from_dir(dir: &std::path::Path) -> Self {
        let mut registry = Self::built_in();
        let mut files = Vec::new();
        collect_advancement_files(dir, &mut files, 512);
        for path in files {
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            if raw.len() > 64 * 1024 {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            if let Some(d) = parse_advancement_json(&path, &value) {
                registry.defs.insert(d.id.clone(), d);
            }
        }
        registry
    }

    /// All registered advancement IDs, sorted.
    #[must_use]
    pub fn ids(&self) -> Vec<&str> {
        self.defs.keys().map(String::as_str).collect()
    }

    /// Definition for `id`, if registered.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&AdvancementDef> {
        self.defs.get(id)
    }

    /// Number of registered definitions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.defs.len()
    }

    /// `true` when no definitions are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }
}

fn collect_advancement_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>, cap: usize) {
    if out.len() >= cap {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_advancement_files(&path, out, cap);
        } else if path.extension().is_some_and(|e| e == "json")
            && path
                .components()
                .any(|c| c.as_os_str() == "advancement" || c.as_os_str() == "advancements")
        {
            out.push(path);
            if out.len() >= cap {
                return;
            }
        }
    }
}

fn parse_advancement_json(
    path: &std::path::Path,
    value: &serde_json::Value,
) -> Option<AdvancementDef> {
    // ID from the `advancement/<relative>.json` path tail, else `id` field.
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            let text = path.to_string_lossy().replace('\\', "/");
            let marker = "/advancement/";
            let idx = text.find(marker)?;
            let rel = &text[idx + marker.len()..];
            let rel = rel.strip_suffix(".json")?;
            Some(format!("minecraft:{rel}"))
        })?;
    let parent = value
        .get("parent")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    let mut criteria = Vec::new();
    if let Some(obj) = value.get("criteria").and_then(serde_json::Value::as_object) {
        for crit in obj.values() {
            let trigger = crit
                .get("trigger")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            criteria.push(criterion_from_trigger(trigger, crit));
        }
    }
    let reward_xp = value
        .get("rewards")
        .and_then(|r| r.get("experience"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    Some(AdvancementDef {
        id,
        parent,
        criteria,
        reward_xp,
    })
}

fn criterion_item(crit: &serde_json::Value, field: &str) -> Option<String> {
    crit.get("conditions")?
        .get(field)?
        .as_array()?
        .first()?
        .get("items")?
        .as_array()?
        .first()?
        .as_str()
        .map(ToOwned::to_owned)
}

fn criterion_from_trigger(trigger: &str, crit: &serde_json::Value) -> Criterion {
    match trigger {
        "minecraft:inventory_changed" => criterion_item(crit, "items")
            .map(Criterion::InventoryItem)
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:placed_block" => crit
            .get("conditions")
            .and_then(|c| c.get("block"))
            .and_then(serde_json::Value::as_str)
            .map(|s| Criterion::BlockPlaced(s.to_owned()))
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:slept_in_bed" => Criterion::Slept,
        "minecraft:player_killed_entity" => crit
            .get("conditions")
            .and_then(|c| c.get("entity"))
            .and_then(|c| c.get("type"))
            .and_then(serde_json::Value::as_str)
            .map(|s| Criterion::KillEntity(s.to_owned()))
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        _ => Criterion::Unsupported(trigger.to_owned()),
    }
}

/// Tracks granted advancements and per-criterion progress for one player.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdvancementTracker {
    granted: BTreeSet<String>,
    /// Criterion keys completed per advancement ID (partial progress).
    progress: BTreeMap<String, BTreeSet<String>>,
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
        self.progress.remove(advancement.trim());
        self.granted.remove(advancement.trim())
    }

    /// Revokes all granted advancements, returning how many were removed.
    pub fn revoke_all(&mut self) -> usize {
        let count = self.granted.len();
        self.granted.clear();
        self.progress.clear();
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

    /// Granted IDs, sorted.
    #[must_use]
    pub fn granted_ids(&self) -> Vec<String> {
        self.granted.iter().cloned().collect()
    }

    /// Persisted partial progress as `(advancement_id, criterion_key)` pairs.
    #[must_use]
    pub fn progress_pairs(&self) -> Vec<(String, String)> {
        self.progress
            .iter()
            .flat_map(|(id, keys)| keys.iter().map(move |k| (id.clone(), k.clone())))
            .collect()
    }

    /// Restores a tracker from persisted granted IDs + progress pairs.
    #[must_use]
    pub fn from_persisted(granted: &[String], progress: &[(String, String)]) -> Self {
        let mut tracker = Self::default();
        for id in granted {
            tracker.grant(id);
        }
        for (id, key) in progress {
            tracker
                .progress
                .entry(id.clone())
                .or_default()
                .insert(key.clone());
        }
        tracker
    }

    /// Evaluates one event against every registered definition.
    /// Returns newly completed grants (reward XP + chat are caller's job).
    pub fn evaluate(
        &mut self,
        event: &AdvancementEvent,
        registry: &AdvancementRegistry,
    ) -> Vec<AdvancementGrant> {
        let mut grants = Vec::new();
        for (id, d) in &registry.defs {
            if self.granted.contains(id) {
                continue;
            }
            let matched: Vec<String> = d
                .criteria
                .iter()
                .filter(|criterion| criterion.matches(event))
                .map(Criterion::key)
                .collect();
            if matched.is_empty() {
                continue;
            }
            let done = self.progress.entry(id.clone()).or_default();
            for key in matched {
                done.insert(key);
            }
            let complete =
                !d.criteria.is_empty() && d.criteria.iter().all(|c| done.contains(&c.key()));
            if complete {
                self.granted.insert(id.clone());
                self.progress.remove(id);
                grants.push(AdvancementGrant {
                    id: id.clone(),
                    reward_xp: d.reward_xp,
                });
            }
        }
        grants
    }

    /// Convenience: evaluate and grant a single-criterion definition by event.
    pub fn on_event(
        &mut self,
        event: &AdvancementEvent,
        registry: &AdvancementRegistry,
    ) -> Vec<AdvancementGrant> {
        self.evaluate(event, registry)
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

    #[test]
    fn criteria_events_grant_and_persist_progress() {
        let registry = AdvancementRegistry::built_in();
        let mut tracker = AdvancementTracker::default();
        assert!(
            tracker
                .evaluate(
                    &AdvancementEvent::InventoryItem("minecraft:oak_log".into()),
                    &registry
                )
                .iter()
                .any(|g| g.id == "minecraft:story/root")
        );
        // Re-evaluating does not re-grant.
        assert!(
            tracker
                .evaluate(
                    &AdvancementEvent::InventoryItem("minecraft:oak_log".into()),
                    &registry
                )
                .is_empty()
        );
        assert!(
            tracker
                .evaluate(
                    &AdvancementEvent::BlockBroken("minecraft:stone".into()),
                    &registry
                )
                .iter()
                .any(|g| g.id == "minecraft:story/mine_stone")
        );
        let grants = tracker.evaluate(
            &AdvancementEvent::DimensionTravel(DimensionId::Nether),
            &registry,
        );
        assert!(
            grants
                .iter()
                .any(|g| g.id == "minecraft:story/enter_the_nether")
        );
        // Persistence roundtrip keeps grants and partial progress.
        let restored =
            AdvancementTracker::from_persisted(&tracker.granted_ids(), &tracker.progress_pairs());
        assert_eq!(restored, tracker);
    }

    #[test]
    fn datapack_loader_parses_json_or_falls_back() {
        let dir = std::env::temp_dir().join(format!("rad-adv-test-{}", std::process::id()));
        let adv_dir = dir
            .join("data")
            .join("minecraft")
            .join("advancement")
            .join("story");
        std::fs::create_dir_all(&adv_dir).unwrap();
        std::fs::write(
            adv_dir.join("mine_stone.json"),
            r#"{"parent":"minecraft:story/root","criteria":{"c":{"trigger":"minecraft:inventory_changed","conditions":{"items":[{"items":["minecraft:stone"]}]}}},"rewards":{"experience":7}}"#,
        )
        .unwrap();
        let registry = AdvancementRegistry::load_from_dir(&dir);
        let d = registry
            .get("minecraft:story/mine_stone")
            .expect("loaded def");
        assert_eq!(d.reward_xp, 7);
        assert_eq!(d.parent.as_deref(), Some("minecraft:story/root"));
        // Missing dir falls back to built-in.
        let fallback = AdvancementRegistry::load_from_dir(&dir.join("nope"));
        assert!(fallback.get("minecraft:story/root").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
