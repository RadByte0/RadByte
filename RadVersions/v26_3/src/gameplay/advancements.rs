//! Player advancement tracking: criteria evaluation, a datapack-driven
//! registry subset, and per-player progress that persists via playerdata.
//!
//! Vanilla datapack JSON (`data/<ns>/advancement/**.json`) is loaded when
//! present under a datapack directory; the 26.3 jar in this repo ships no
//! extracted datapack (`versions/26.3/` contains only `server-26.3.jar`),
//! so [`AdvancementRegistry::built_in`] - a curated subset covering the
//! criteria kinds this server can observe - is the fallback. Loaded JSON
//! is parsed for `parent`, criteria (including `requirements` OR/AND
//! groups), display metadata and rewards; unknown criterion triggers map
//! to [`Criterion::Unsupported`] and never complete, which keeps the
//! loader honest instead of fabricating grants.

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
    /// Player consumed an item by resource name.
    ItemConsumed(String),
    /// Player enchanted an item by resource name.
    Enchanted(String),
    /// Player completed a villager trade (villager or traded item name).
    Traded(String),
    /// Player tamed an animal by resource name.
    Tamed(String),
    /// Player bred animals; carries the child's resource name.
    Bred(String),
    /// Player fished up an item by resource name.
    Fished(String),
    /// Player was affected by levitation.
    Levitated,
    /// Player used an eye of ender.
    UsedEnderEye,
    /// Player shot a crossbow.
    ShotCrossbow,
    /// Player started riding an entity by resource name.
    Rode(String),
}

/// One criterion of an advancement definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Criterion {
    /// `minecraft:inventory_changed` for a specific item.
    InventoryItem(String),
    /// `minecraft:inventory_changed` where any of these items matches.
    InventoryAny(Vec<String>),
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
    /// `minecraft:consume_item` for a specific item.
    Consumed(String),
    /// `minecraft:enchanted_item` for a specific item.
    Enchanted(String),
    /// `minecraft:villager_trade` for a specific villager/item.
    Traded(String),
    /// `minecraft:tame_animal` for a specific entity type.
    Tamed(String),
    /// `minecraft:bred_animals` for a specific child entity type.
    Bred(String),
    /// `minecraft:fishing_rod_hooked` for a specific item.
    Fished(String),
    /// `minecraft:levitation`.
    Levitated,
    /// `minecraft:used_ender_eye`.
    UsedEnderEye,
    /// `minecraft:shot_crossbow`.
    ShotCrossbow,
    /// `minecraft:started_riding` / `ride_entity_in_lava` for an entity type.
    Rode(String),
    /// A trigger this subset does not evaluate; kept for load fidelity.
    Unsupported(String),
}

impl Criterion {
    /// Stable key used in persisted per-criterion progress.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::InventoryItem(item) => format!("inventory:{item}"),
            Self::InventoryAny(items) => format!("inventory_any:{}", items.join(",")),
            Self::BlockPlaced(block) => format!("placed:{block}"),
            Self::BlockBroken(block) => format!("broken:{block}"),
            Self::KillEntity(entity) => format!("kill:{entity}"),
            Self::Slept => "slept".to_owned(),
            Self::Dimension(dim) => format!("dimension:{}", dim.resource_name()),
            Self::Consumed(item) => format!("consumed:{item}"),
            Self::Enchanted(item) => format!("enchanted:{item}"),
            Self::Traded(what) => format!("traded:{what}"),
            Self::Tamed(entity) => format!("tamed:{entity}"),
            Self::Bred(entity) => format!("bred:{entity}"),
            Self::Fished(item) => format!("fished:{item}"),
            Self::Levitated => "levitated".to_owned(),
            Self::UsedEnderEye => "ender_eye".to_owned(),
            Self::ShotCrossbow => "crossbow".to_owned(),
            Self::Rode(entity) => format!("rode:{entity}"),
            Self::Unsupported(name) => format!("unsupported:{name}"),
        }
    }

    fn matches(&self, event: &AdvancementEvent) -> bool {
        match (self, event) {
            (Self::InventoryItem(want), AdvancementEvent::InventoryItem(got)) => want == got,
            (Self::InventoryAny(want), AdvancementEvent::InventoryItem(got)) => {
                want.iter().any(|w| w == got)
            }
            (Self::BlockPlaced(want), AdvancementEvent::BlockPlaced(got)) => want == got,
            (Self::BlockBroken(want), AdvancementEvent::BlockBroken(got)) => want == got,
            (Self::KillEntity(want), AdvancementEvent::KillEntity(got)) => want == got,
            (Self::Slept, AdvancementEvent::Slept) => true,
            (Self::Dimension(want), AdvancementEvent::DimensionTravel(got)) => want == got,
            (Self::Consumed(want), AdvancementEvent::ItemConsumed(got)) => want == got,
            (Self::Enchanted(want), AdvancementEvent::Enchanted(got)) => want == got,
            (Self::Traded(want), AdvancementEvent::Traded(got)) => want == got,
            (Self::Tamed(want), AdvancementEvent::Tamed(got)) => want == got,
            (Self::Bred(want), AdvancementEvent::Bred(got)) => want == got,
            (Self::Fished(want), AdvancementEvent::Fished(got)) => want == got,
            (Self::Levitated, AdvancementEvent::Levitated) => true,
            (Self::UsedEnderEye, AdvancementEvent::UsedEnderEye) => true,
            (Self::ShotCrossbow, AdvancementEvent::ShotCrossbow) => true,
            (Self::Rode(want), AdvancementEvent::Rode(got)) => want == got,
            _ => false,
        }
    }
}

/// Advancement display frame (`task`, `goal`, `challenge`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AdvancementFrame {
    /// Ordinary advancement.
    #[default]
    Task,
    /// Goal (larger toast).
    Goal,
    /// Challenge (highest frame).
    Challenge,
}

/// Display metadata of one advancement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancementDisplay {
    /// Title text.
    pub title: String,
    /// Description text.
    pub description: String,
    /// Icon item resource name.
    pub icon_item: Option<String>,
    /// Toast frame.
    pub frame: AdvancementFrame,
    /// Hidden from the advancement screen.
    pub hidden: bool,
    /// Tab background texture (root advancements only).
    pub background: Option<String>,
    /// Whether a toast is shown.
    pub show_toast: bool,
    /// Whether completion is announced in chat.
    pub announce_to_chat: bool,
}

/// Rewards granted on completion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdvancementRewards {
    /// Experience points.
    pub experience: u32,
    /// Recipe IDs unlocked.
    pub recipes: Vec<String>,
    /// Loot table IDs rolled into the player inventory.
    pub loot: Vec<String>,
    /// Function run on completion.
    pub function: Option<String>,
}

/// One advancement definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancementDef {
    /// Namespaced advancement ID.
    pub id: String,
    /// Parent advancement ID, if any.
    pub parent: Option<String>,
    /// Criteria (flat list; see `requirements` for the AND/OR shape).
    pub criteria: Vec<Criterion>,
    /// Requirements groups as criterion keys: groups are ANDed, keys
    /// inside a group are ORed. Defaults to one group per criterion.
    pub requirements: Vec<Vec<String>>,
    /// Experience reward granted on completion.
    pub reward_xp: u32,
    /// Full rewards structure (recipes, loot, function).
    pub rewards: AdvancementRewards,
    /// Display metadata when the advancement is shown.
    pub display: Option<AdvancementDisplay>,
}

/// A newly completed advancement (reward + chat trigger for the caller).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancementGrant {
    /// Advancement ID granted.
    pub id: String,
    /// Experience points to award the player.
    pub reward_xp: u32,
    /// Recipe IDs to unlock.
    pub reward_recipes: Vec<String>,
    /// Loot tables to roll.
    pub reward_loot: Vec<String>,
    /// Function to run.
    pub reward_function: Option<String>,
    /// Display metadata for the toast (when `show_toast`).
    pub display: Option<AdvancementDisplay>,
}

/// Advancement definitions, keyed by ID.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdvancementRegistry {
    defs: BTreeMap<String, AdvancementDef>,
}

fn def(id: &str, parent: Option<&str>, criteria: Vec<Criterion>, reward_xp: u32) -> AdvancementDef {
    let requirements = criteria.iter().map(|c| vec![c.key()]).collect();
    AdvancementDef {
        id: id.to_owned(),
        parent: parent.map(ToOwned::to_owned),
        criteria,
        requirements,
        reward_xp,
        rewards: AdvancementRewards {
            experience: reward_xp,
            ..Default::default()
        },
        display: None,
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
                "minecraft:story/mine_diamond",
                Some("minecraft:story/root"),
                vec![C::InventoryItem("minecraft:diamond".into())],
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
                "minecraft:adventure/obtain_armor",
                Some("minecraft:story/root"),
                vec![C::InventoryAny(vec![
                    "minecraft:iron_helmet".into(),
                    "minecraft:iron_chestplate".into(),
                    "minecraft:iron_leggings".into(),
                    "minecraft:iron_boots".into(),
                ])],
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

fn text_component(value: &serde_json::Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    if let Some(text) = value.get("text").and_then(serde_json::Value::as_str) {
        return text.to_owned();
    }
    if let Some(text) = value.get("translate").and_then(serde_json::Value::as_str) {
        return text.to_owned();
    }
    String::new()
}

fn parse_display(value: &serde_json::Value) -> Option<AdvancementDisplay> {
    let display = value.get("display")?;
    let frame = match display
        .get("frame")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("task")
    {
        "goal" => AdvancementFrame::Goal,
        "challenge" => AdvancementFrame::Challenge,
        _ => AdvancementFrame::Task,
    };
    Some(AdvancementDisplay {
        title: display.get("title").map(text_component).unwrap_or_default(),
        description: display
            .get("description")
            .map(text_component)
            .unwrap_or_default(),
        icon_item: display
            .get("icon")
            .and_then(|i| i.get("item"))
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
        frame,
        hidden: display
            .get("hidden")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        background: display
            .get("background")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
        show_toast: display
            .get("show_toast")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true),
        announce_to_chat: display
            .get("announce_to_chat")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true),
    })
}

fn parse_rewards(value: &serde_json::Value) -> AdvancementRewards {
    let Some(rewards) = value.get("rewards") else {
        return AdvancementRewards::default();
    };
    let strings = |field: &str| -> Vec<String> {
        rewards
            .get(field)
            .and_then(serde_json::Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    AdvancementRewards {
        experience: rewards
            .get("experience")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32,
        recipes: strings("recipes"),
        loot: strings("loot"),
        function: rewards
            .get("function")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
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
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    if let Some(obj) = value.get("criteria").and_then(serde_json::Value::as_object) {
        for (name, crit) in obj {
            let trigger = crit
                .get("trigger")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let criterion = criterion_from_trigger(trigger, crit);
            names.insert(name.clone(), criterion.key());
            criteria.push(criterion);
        }
    }
    let requirements = match value
        .get("requirements")
        .and_then(serde_json::Value::as_array)
    {
        Some(groups) => groups
            .iter()
            .filter_map(serde_json::Value::as_array)
            .map(|group| {
                group
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(|name| names.get(name).cloned())
                    .collect()
            })
            .collect(),
        None => criteria.iter().map(|c| vec![c.key()]).collect(),
    };
    let rewards = parse_rewards(value);
    let reward_xp = rewards.experience;
    Some(AdvancementDef {
        id,
        parent,
        criteria,
        requirements,
        reward_xp,
        rewards,
        display: parse_display(value),
    })
}

fn item_names_from_predicate(crit: &serde_json::Value, field: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(predicates) = crit
        .get("conditions")
        .and_then(|c| c.get(field))
        .and_then(serde_json::Value::as_array)
    else {
        return out;
    };
    for predicate in predicates {
        let Some(items) = predicate.get("items") else {
            continue;
        };
        match items {
            serde_json::Value::String(name) => out.push(name.clone()),
            serde_json::Value::Array(list) => out.extend(
                list.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(ToOwned::to_owned),
            ),
            _ => {}
        }
    }
    out
}

fn entity_type_from(crit: &serde_json::Value, path: &[&str]) -> Option<String> {
    let mut node = crit.get("conditions")?;
    for field in path {
        node = node.get(field)?;
    }
    node.get("type")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
}

fn dimension_from(crit: &serde_json::Value) -> Option<DimensionId> {
    let conditions = crit.get("conditions")?;
    let name = conditions
        .get("location")
        .and_then(|l| l.get("dimension"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            conditions
                .get("player")
                .and_then(serde_json::Value::as_array)
                .and_then(|a| a.first())
                .and_then(|p| p.get("location"))
                .and_then(|l| l.get("dimension"))
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| conditions.get("to").and_then(serde_json::Value::as_str))?;
    [
        DimensionId::Overworld,
        DimensionId::Nether,
        DimensionId::End,
    ]
    .into_iter()
    .find(|d| d.resource_name() == name)
}

fn criterion_from_trigger(trigger: &str, crit: &serde_json::Value) -> Criterion {
    match trigger {
        "minecraft:inventory_changed" => {
            let items = item_names_from_predicate(crit, "items");
            match items.len() {
                0 => Criterion::Unsupported(trigger.to_owned()),
                1 => Criterion::InventoryItem(items[0].clone()),
                _ => Criterion::InventoryAny(items),
            }
        }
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
        "minecraft:location" | "minecraft:changed_dimension" => dimension_from(crit)
            .map(Criterion::Dimension)
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:consume_item" => item_names_from_predicate(crit, "item")
            .into_iter()
            .next()
            .map(Criterion::Consumed)
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:enchanted_item" => item_names_from_predicate(crit, "item")
            .into_iter()
            .next()
            .map(Criterion::Enchanted)
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:villager_trade" => entity_type_from(crit, &["villager"])
            .map(Criterion::Traded)
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:tame_animal" => entity_type_from(crit, &["entity"])
            .map(Criterion::Tamed)
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:bred_animals" => entity_type_from(crit, &["child"])
            .map(Criterion::Bred)
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:fishing_rod_hooked" => item_names_from_predicate(crit, "item")
            .into_iter()
            .next()
            .map(Criterion::Fished)
            .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned())),
        "minecraft:levitation" => Criterion::Levitated,
        "minecraft:used_ender_eye" => Criterion::UsedEnderEye,
        "minecraft:shot_crossbow" => Criterion::ShotCrossbow,
        "minecraft:started_riding" | "minecraft:ride_entity_in_lava" => {
            entity_type_from(crit, &["entity"])
                .map(Criterion::Rode)
                .unwrap_or_else(|| Criterion::Unsupported(trigger.to_owned()))
        }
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
    ///
    /// Requirements groups are ANDed while the criterion keys inside a
    /// group are ORed, matching vanilla `requirements` semantics.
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
            let complete = !d.requirements.is_empty()
                && d.requirements
                    .iter()
                    .all(|group| group.iter().any(|key| done.contains(key)));
            if complete {
                self.granted.insert(id.clone());
                self.progress.remove(id);
                grants.push(AdvancementGrant {
                    id: id.clone(),
                    reward_xp: d.reward_xp,
                    reward_recipes: d.rewards.recipes.clone(),
                    reward_loot: d.rewards.loot.clone(),
                    reward_function: d.rewards.function.clone(),
                    display: d.display.clone(),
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
    fn multi_item_inventory_criterion_and_new_event_kinds_match() {
        let registry = AdvancementRegistry::built_in();
        let mut tracker = AdvancementTracker::default();
        let grants = tracker.evaluate(
            &AdvancementEvent::InventoryItem("minecraft:iron_leggings".into()),
            &registry,
        );
        assert!(
            grants
                .iter()
                .any(|g| g.id == "minecraft:adventure/obtain_armor")
        );

        let mut tracker = AdvancementTracker::default();
        let grants = tracker.evaluate(
            &AdvancementEvent::ItemConsumed("minecraft:golden_apple".into()),
            &AdvancementRegistry::default(),
        );
        assert!(grants.is_empty());

        let mut registry = AdvancementRegistry::default();
        registry.defs.insert(
            "test:consume".to_owned(),
            def(
                "test:consume",
                None,
                vec![Criterion::Consumed("minecraft:bread".into())],
                3,
            ),
        );
        let mut tracker = AdvancementTracker::default();
        let grants = tracker.evaluate(
            &AdvancementEvent::ItemConsumed("minecraft:bread".into()),
            &registry,
        );
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].reward_xp, 3);
    }

    #[test]
    fn requirements_groups_or_within_and_across() {
        // group 1: A or B, group 2: C -> both groups required.
        let mut registry = AdvancementRegistry::default();
        let criteria = vec![
            Criterion::InventoryItem("minecraft:a".into()),
            Criterion::InventoryItem("minecraft:b".into()),
            Criterion::Slept,
        ];
        registry.defs.insert(
            "test:groups".to_owned(),
            AdvancementDef {
                id: "test:groups".into(),
                parent: None,
                requirements: vec![
                    vec![criteria[0].key(), criteria[1].key()],
                    vec![criteria[2].key()],
                ],
                reward_xp: 1,
                rewards: AdvancementRewards {
                    experience: 1,
                    ..Default::default()
                },
                display: None,
                criteria,
            },
        );
        let mut tracker = AdvancementTracker::default();
        assert!(
            tracker
                .evaluate(
                    &AdvancementEvent::InventoryItem("minecraft:a".into()),
                    &registry
                )
                .is_empty()
        );
        // B also satisfies group 1 (OR), but group 2 is still missing.
        assert!(
            tracker
                .evaluate(
                    &AdvancementEvent::InventoryItem("minecraft:b".into()),
                    &registry
                )
                .is_empty()
        );
        let grants = tracker.evaluate(&AdvancementEvent::Slept, &registry);
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].id, "test:groups");
    }

    #[test]
    fn advancement_progress_survives_relog_and_still_completes() {
        let criteria = vec![
            Criterion::InventoryItem("minecraft:a".into()),
            Criterion::Slept,
        ];
        let mut registry = AdvancementRegistry::default();
        registry.defs.insert(
            "test:relog".to_owned(),
            AdvancementDef {
                id: "test:relog".into(),
                parent: None,
                requirements: vec![vec![criteria[0].key()], vec![criteria[1].key()]],
                reward_xp: 7,
                rewards: AdvancementRewards {
                    experience: 7,
                    recipes: vec!["minecraft:stone_pickaxe".into()],
                    ..Default::default()
                },
                display: None,
                criteria,
            },
        );
        let mut tracker = AdvancementTracker::default();
        // The first criterion completes before the player disconnects.
        assert!(
            tracker
                .evaluate(
                    &AdvancementEvent::InventoryItem("minecraft:a".into()),
                    &registry
                )
                .is_empty()
        );
        // Relog: the server persists granted ids + progress pairs and
        // rebuilds a fresh tracker on login.
        let saved_granted = tracker.granted_ids();
        let saved_progress = tracker.progress_pairs();
        let mut tracker = AdvancementTracker::from_persisted(&saved_granted, &saved_progress);
        assert!(!tracker.is_granted("test:relog"));
        // The remaining criterion still completes after the relog.
        let grants = tracker.evaluate(&AdvancementEvent::Slept, &registry);
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].id, "test:relog");
        assert_eq!(grants[0].reward_xp, 7);
        assert_eq!(
            grants[0].reward_recipes,
            vec!["minecraft:stone_pickaxe".to_owned()]
        );
        // A second relog keeps the grant and never re-grants.
        let mut restored =
            AdvancementTracker::from_persisted(&tracker.granted_ids(), &tracker.progress_pairs());
        assert!(restored.is_granted("test:relog"));
        assert!(
            restored
                .evaluate(&AdvancementEvent::Slept, &registry)
                .is_empty()
        );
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
            r#"{"parent":"minecraft:story/root","display":{"title":{"text":"Stone Age"},"description":"Mine stone","icon":{"item":"minecraft:stone"},"frame":"goal","show_toast":false,"announce_to_chat":false},"criteria":{"c":{"trigger":"minecraft:inventory_changed","conditions":{"items":[{"items":["minecraft:stone"]}]}}},"rewards":{"experience":7,"recipes":["minecraft:stone_pickaxe"],"loot":["minecraft:chests/simple_dungeon"],"function":"minecraft:test/reward"}}"#,
        )
        .unwrap();
        let registry = AdvancementRegistry::load_from_dir(&dir);
        let d = registry
            .get("minecraft:story/mine_stone")
            .expect("loaded def");
        assert_eq!(d.reward_xp, 7);
        assert_eq!(d.rewards.recipes, vec!["minecraft:stone_pickaxe"]);
        assert_eq!(d.rewards.loot, vec!["minecraft:chests/simple_dungeon"]);
        assert_eq!(d.rewards.function.as_deref(), Some("minecraft:test/reward"));
        assert_eq!(d.parent.as_deref(), Some("minecraft:story/root"));
        let display = d.display.as_ref().unwrap();
        assert_eq!(display.title, "Stone Age");
        assert_eq!(display.frame, AdvancementFrame::Goal);
        assert!(!display.show_toast);
        assert!(!display.announce_to_chat);
        assert_eq!(display.icon_item.as_deref(), Some("minecraft:stone"));

        // Missing dir falls back to built-in.
        let fallback = AdvancementRegistry::load_from_dir(&dir.join("nope"));
        assert!(fallback.get("minecraft:story/root").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn location_trigger_maps_to_dimension_and_unknown_triggers_stay_unsupported() {
        let dir = std::env::temp_dir().join(format!("rad-adv-loc-{}", std::process::id()));
        let adv_dir = dir.join("data").join("minecraft").join("advancement");
        std::fs::create_dir_all(&adv_dir).unwrap();
        std::fs::write(
            adv_dir.join("loc.json"),
            r#"{"criteria":{"c":{"trigger":"minecraft:location","conditions":{"player":[{"location":{"dimension":"minecraft:the_nether"}}]}},"mystery":{"trigger":"minecraft:not_a_real_trigger"}}}"#,
        )
        .unwrap();
        let registry = AdvancementRegistry::load_from_dir(&dir);
        let d = registry.get("minecraft:loc").expect("loaded def");
        assert!(
            d.criteria
                .contains(&Criterion::Dimension(DimensionId::Nether))
        );
        assert!(d.criteria.iter().any(
            |c| matches!(c, Criterion::Unsupported(t) if t == "minecraft:not_a_real_trigger")
        ));
        // Two required criteria: the supported one alone never completes it.
        let mut tracker = AdvancementTracker::default();
        assert!(
            tracker
                .evaluate(
                    &AdvancementEvent::DimensionTravel(DimensionId::Nether),
                    &registry
                )
                .iter()
                .all(|g| g.id != "minecraft:loc")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
