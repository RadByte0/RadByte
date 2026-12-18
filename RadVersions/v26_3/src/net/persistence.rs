//! Player save data and vanilla stats JSON serialization.

use super::*;

static TMP_WRITE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Returns a collision-free temporary file suffix (`<pid>.<seq>.tmp`) for atomic writes.
pub(crate) fn unique_tmp_suffix() -> String {
    let seq = TMP_WRITE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}.{seq}.tmp", std::process::id())
}

/// Per-player tracked statistics (M10).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlayerStats {
    /// Total blocks broken.
    pub blocks_broken: u64,
    /// Total blocks placed.
    pub blocks_placed: u64,
    /// Total mobs killed.
    pub mobs_killed: u64,
}

/// Serializable inventory slot persisted in [`SavedPlayerData`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedSlot {
    /// Stack count (`0` for empty).
    pub count: i32,
    /// Protocol item ID (`0` for empty).
    pub item_id: i32,
    /// Optional item data components patch.
    #[serde(
        default,
        skip_serializing_if = "rad_core::packet::play::ItemComponentPatch::is_empty"
    )]
    pub components: rad_core::packet::play::ItemComponentPatch,
}

/// Serializable per-player state persisted under `world/playerdata/<uuid>.dat`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SavedPlayerData {
    /// World X coordinate.
    pub x: f64,
    /// World Y coordinate.
    pub y: f64,
    /// World Z coordinate.
    pub z: f64,
    /// Head yaw in degrees.
    pub yaw: f32,
    /// Head pitch in degrees.
    pub pitch: f32,
    /// Current health.
    pub hp: f32,
    /// Current food level.
    pub food: i32,
    /// Current food saturation.
    pub saturation: f32,
    /// Persisted XP level (`>= 0`).
    #[serde(default)]
    pub xp_level: i32,
    /// Persisted XP bar progress (`0.0..1.0`).
    #[serde(default)]
    pub xp_progress: f32,
    /// Persisted total XP points (`>= 0`).
    #[serde(default)]
    pub total_xp: i32,
    /// Active game mode.
    pub game_mode: u8,
    /// Persisted inventory slots (`46` entries).
    #[serde(default)]
    pub inventory: Vec<SavedSlot>,
    /// Selected hotbar index (`0..=8`).
    #[serde(default)]
    pub selected_hotbar: u8,
    /// Active dimension for this player.
    #[serde(default)]
    pub dimension: crate::world::worldgen::DimensionId,
    /// Tracked gameplay statistics for this player.
    #[serde(default)]
    pub stats: PlayerStats,
    /// Persisted bed respawn point (vanilla `SpawnX/Y/Z` + dimension).
    #[serde(default)]
    pub bed_spawn: Option<BedSpawn>,
    /// Granted advancement IDs (persisted across relogin).
    #[serde(default)]
    pub advancements: Vec<String>,
    /// Partial advancement criterion progress `(advancement, criterion_key)`.
    #[serde(default)]
    pub advancement_progress: Vec<(String, String)>,
}

/// Persisted bed respawn point.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BedSpawn {
    /// World X coordinate.
    pub x: f64,
    /// World Y coordinate.
    pub y: f64,
    /// World Z coordinate.
    pub z: f64,
    /// Dimension of the bed.
    pub dimension: crate::world::worldgen::DimensionId,
}

impl Default for SavedPlayerData {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            hp: 20.0,
            food: 20,
            saturation: 5.0,
            xp_level: 0,
            xp_progress: 0.0,
            total_xp: 0,
            game_mode: 0,
            inventory: Vec::new(),
            selected_hotbar: 0,
            dimension: crate::world::worldgen::DimensionId::default(),
            stats: PlayerStats::default(),
            bed_spawn: None,
            advancements: Vec::new(),
            advancement_progress: Vec::new(),
        }
    }
}

/// Root keys this server owns in `playerdata/<uuid>.dat`.
///
/// Every other root tag (attributes, effects, ender chest, ...) belongs to
/// systems RadByte does not implement and must survive a save unchanged.
const OWNED_PLAYER_ROOT_KEYS: &[&str] = &[
    "DataVersion",
    "Pos",
    "Rotation",
    "Health",
    "foodLevel",
    "foodSaturationLevel",
    "XpLevel",
    "XpP",
    "XpTotal",
    "playerGameType",
    "SelectedItemSlot",
    "Dimension",
    "Inventory",
    "rad_stats",
    "SpawnX",
    "SpawnY",
    "SpawnZ",
    "SpawnDimension",
    "SpawnForced",
    "rad_bed_spawn",
    "rad_advancements",
    "rad_advancement_progress",
];

impl SavedPlayerData {
    /// Read-modify-write merge into an existing player record root.
    ///
    /// Starts from `existing` (the decoded on-disk record), removes only the
    /// tags this server owns and writes its own fields over the rest. Every
    /// unowned root tag - attributes, effects, ender chest, stats JSON is a
    /// separate record - is kept exactly as stored. Use this instead of
    /// [`Self::to_nbt`] when saving over an existing player file; `to_nbt`
    /// stays the fresh-record encoder.
    #[must_use]
    pub fn merge_into_nbt(
        &self,
        existing: &NbtTag,
        registries: &crate::registries::Version26_3Registries,
    ) -> NbtTag {
        let NbtTag::Compound(mut merged) = existing.clone() else {
            return self.to_nbt(registries);
        };
        // Owned keys are removed first so values this save no longer writes
        // (bed spawn cleared, advancements emptied) cannot linger.
        for key in OWNED_PLAYER_ROOT_KEYS {
            merged.remove(*key);
        }
        if let NbtTag::Compound(owned) = self.to_nbt(registries) {
            merged.extend(owned);
        }
        NbtTag::Compound(merged)
    }

    /// Encodes player state into Vanilla-compatible NBT (`playerdata/<uuid>.dat`).
    #[must_use]
    pub fn to_nbt(&self, registries: &crate::registries::Version26_3Registries) -> NbtTag {
        let mut root = std::collections::BTreeMap::new();
        root.insert("DataVersion".to_owned(), NbtTag::Int(5023));
        root.insert(
            "Pos".to_owned(),
            NbtTag::List(vec![
                NbtTag::Double(self.x),
                NbtTag::Double(self.y),
                NbtTag::Double(self.z),
            ]),
        );
        root.insert(
            "Rotation".to_owned(),
            NbtTag::List(vec![NbtTag::Float(self.yaw), NbtTag::Float(self.pitch)]),
        );
        root.insert("Health".to_owned(), NbtTag::Float(self.hp));
        root.insert("foodLevel".to_owned(), NbtTag::Int(self.food));
        root.insert(
            "foodSaturationLevel".to_owned(),
            NbtTag::Float(self.saturation),
        );
        root.insert("XpLevel".to_owned(), NbtTag::Int(self.xp_level.max(0)));
        root.insert(
            "XpP".to_owned(),
            NbtTag::Float(self.xp_progress.clamp(0.0, 0.999_999)),
        );
        root.insert("XpTotal".to_owned(), NbtTag::Int(self.total_xp.max(0)));
        root.insert(
            "playerGameType".to_owned(),
            NbtTag::Int(i32::from(self.game_mode)),
        );
        root.insert(
            "SelectedItemSlot".to_owned(),
            NbtTag::Int(i32::from(self.selected_hotbar)),
        );
        root.insert(
            "Dimension".to_owned(),
            NbtTag::String(self.dimension.resource_name().to_owned()),
        );

        let inv_list: Vec<NbtTag> = self
            .inventory
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.count > 0 && slot.item_id > 0)
            .filter_map(|(idx, slot)| {
                let vanilla_slot: i8 = match idx {
                    36..=44 => (idx - 36) as i8,
                    9..=35 => idx as i8,
                    5 => 103,
                    6 => 102,
                    7 => 101,
                    8 => 100,
                    45 => -106,
                    _ => return None,
                };
                let name = registries.item_name_by_id(slot.item_id)?;
                let mut item = std::collections::BTreeMap::new();
                item.insert("Slot".to_owned(), NbtTag::Byte(vanilla_slot));
                item.insert("id".to_owned(), NbtTag::String(name.to_owned()));
                item.insert("count".to_owned(), NbtTag::Int(slot.count.clamp(1, 64)));
                if let Some(comp_tag) = encode_item_components_nbt(&slot.components) {
                    item.insert("components".to_owned(), comp_tag);
                }
                Some(NbtTag::Compound(item))
            })
            .collect();
        root.insert("Inventory".to_owned(), NbtTag::List(inv_list));

        let mut stats_tag = std::collections::BTreeMap::new();
        stats_tag.insert(
            "blocks_broken".to_owned(),
            NbtTag::Long(self.stats.blocks_broken as i64),
        );
        stats_tag.insert(
            "blocks_placed".to_owned(),
            NbtTag::Long(self.stats.blocks_placed as i64),
        );
        stats_tag.insert(
            "mobs_killed".to_owned(),
            NbtTag::Long(self.stats.mobs_killed as i64),
        );
        root.insert("rad_stats".to_owned(), NbtTag::Compound(stats_tag));

        if let Some(bed) = &self.bed_spawn {
            // Vanilla fields (block-int coords) + exact RadByte compound
            // (doubles + dimension) so the .5/.5625 offsets survive.
            root.insert("SpawnX".to_owned(), NbtTag::Int(bed.x.floor() as i32));
            root.insert("SpawnY".to_owned(), NbtTag::Int(bed.y.floor() as i32));
            root.insert("SpawnZ".to_owned(), NbtTag::Int(bed.z.floor() as i32));
            root.insert(
                "SpawnDimension".to_owned(),
                NbtTag::String(bed.dimension.resource_name().to_owned()),
            );
            root.insert("SpawnForced".to_owned(), NbtTag::Byte(0));
            let mut bed_tag = std::collections::BTreeMap::new();
            bed_tag.insert("X".to_owned(), NbtTag::Double(bed.x));
            bed_tag.insert("Y".to_owned(), NbtTag::Double(bed.y));
            bed_tag.insert("Z".to_owned(), NbtTag::Double(bed.z));
            bed_tag.insert(
                "Dimension".to_owned(),
                NbtTag::String(bed.dimension.resource_name().to_owned()),
            );
            root.insert("rad_bed_spawn".to_owned(), NbtTag::Compound(bed_tag));
        }
        if !self.advancements.is_empty() {
            root.insert(
                "rad_advancements".to_owned(),
                NbtTag::List(
                    self.advancements
                        .iter()
                        .map(|id| NbtTag::String(id.clone()))
                        .collect(),
                ),
            );
        }
        if !self.advancement_progress.is_empty() {
            let pairs: Vec<NbtTag> = self
                .advancement_progress
                .iter()
                .map(|(id, key)| {
                    let mut pair = std::collections::BTreeMap::new();
                    pair.insert("Advancement".to_owned(), NbtTag::String(id.clone()));
                    pair.insert("Criterion".to_owned(), NbtTag::String(key.clone()));
                    NbtTag::Compound(pair)
                })
                .collect();
            root.insert("rad_advancement_progress".to_owned(), NbtTag::List(pairs));
        }

        NbtTag::Compound(root)
    }

    /// Decodes player state from Vanilla-compatible NBT (`playerdata/<uuid>.dat`).
    #[must_use]
    pub fn from_nbt(
        tag: &NbtTag,
        registries: &crate::registries::Version26_3Registries,
    ) -> Option<Self> {
        let NbtTag::Compound(root) = tag else {
            return None;
        };
        let (x, y, z) = match root.get("Pos") {
            Some(NbtTag::List(vals)) if vals.len() == 3 => match (&vals[0], &vals[1], &vals[2]) {
                (NbtTag::Double(x), NbtTag::Double(y), NbtTag::Double(z)) => (*x, *y, *z),
                _ => return None,
            },
            _ => return None,
        };
        let (yaw, pitch) = match root.get("Rotation") {
            Some(NbtTag::List(vals)) if vals.len() == 2 => match (&vals[0], &vals[1]) {
                (NbtTag::Float(yaw), NbtTag::Float(pitch)) => (*yaw, *pitch),
                _ => (0.0, 0.0),
            },
            _ => (0.0, 0.0),
        };
        let hp = match root.get("Health") {
            Some(NbtTag::Float(v)) => *v,
            _ => 20.0,
        };
        let food = match root.get("foodLevel") {
            Some(NbtTag::Int(v)) => *v,
            _ => 20,
        };
        let saturation = match root.get("foodSaturationLevel") {
            Some(NbtTag::Float(v)) => *v,
            _ => 5.0,
        };
        let xp_level = match root.get("XpLevel") {
            Some(NbtTag::Int(v)) => (*v).max(0),
            _ => 0,
        };
        let xp_progress = match root.get("XpP") {
            Some(NbtTag::Float(v)) if v.is_finite() => v.clamp(0.0, 0.999_999),
            _ => 0.0,
        };
        let total_xp = match root.get("XpTotal") {
            Some(NbtTag::Int(v)) => (*v).max(0),
            _ => 0,
        };
        let game_mode = match root.get("playerGameType") {
            Some(NbtTag::Int(v)) => (*v).clamp(0, 3) as u8,
            _ => 0,
        };
        let selected_hotbar = match root.get("SelectedItemSlot") {
            Some(NbtTag::Int(v)) => (*v).clamp(0, 8) as u8,
            _ => 0,
        };
        let dimension = match root.get("Dimension") {
            Some(NbtTag::String(s)) if s == "minecraft:the_nether" => {
                crate::world::worldgen::DimensionId::Nether
            }
            Some(NbtTag::String(s)) if s == "minecraft:the_end" => {
                crate::world::worldgen::DimensionId::End
            }
            _ => crate::world::worldgen::DimensionId::Overworld,
        };

        let mut inventory =
            vec![SavedSlot::default(); crate::gameplay::inventory::PLAYER_INVENTORY_SLOTS];
        if let Some(NbtTag::List(items)) = root.get("Inventory") {
            for entry in items {
                let NbtTag::Compound(map) = entry else {
                    continue;
                };
                let Some(NbtTag::Byte(slot_idx)) = map.get("Slot") else {
                    continue;
                };
                let idx = match *slot_idx {
                    0..=8 => 36 + (*slot_idx as usize),
                    9..=35 => *slot_idx as usize,
                    103 => 5,
                    102 => 6,
                    101 => 7,
                    100 => 8,
                    -106 => 45,
                    _ => continue,
                };
                if idx >= inventory.len() {
                    continue;
                }
                let Some(NbtTag::String(id_name)) = map.get("id") else {
                    continue;
                };
                let Some(item_id) = registries.item_by_name(id_name) else {
                    continue;
                };
                let count = match map.get("count").or_else(|| map.get("Count")) {
                    Some(NbtTag::Int(c)) => (*c).clamp(1, 64),
                    Some(NbtTag::Byte(c)) => i32::from(*c).clamp(1, 64),
                    _ => 1,
                };
                let components = decode_item_components_nbt(map);
                inventory[idx] = SavedSlot {
                    count,
                    item_id,
                    components,
                };
            }
        }

        let stats = match root.get("rad_stats") {
            Some(NbtTag::Compound(st)) => PlayerStats {
                blocks_broken: match st.get("blocks_broken") {
                    Some(NbtTag::Long(v)) => (*v).max(0) as u64,
                    _ => 0,
                },
                blocks_placed: match st.get("blocks_placed") {
                    Some(NbtTag::Long(v)) => (*v).max(0) as u64,
                    _ => 0,
                },
                mobs_killed: match st.get("mobs_killed") {
                    Some(NbtTag::Long(v)) => (*v).max(0) as u64,
                    _ => 0,
                },
            },
            _ => PlayerStats::default(),
        };

        let bed_spawn = parse_bed_spawn(root);
        let advancements: Vec<String> = match root.get("rad_advancements") {
            Some(NbtTag::List(items)) => items
                .iter()
                .filter_map(|i| match i {
                    NbtTag::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let advancement_progress: Vec<(String, String)> = match root.get("rad_advancement_progress")
        {
            Some(NbtTag::List(items)) => items
                .iter()
                .filter_map(|i| match i {
                    NbtTag::Compound(pair) => {
                        match (pair.get("Advancement"), pair.get("Criterion")) {
                            (Some(NbtTag::String(a)), Some(NbtTag::String(c))) => {
                                Some((a.clone(), c.clone()))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };

        Some(Self {
            x,
            y,
            z,
            yaw,
            pitch,
            hp,
            food,
            saturation,
            xp_level,
            xp_progress,
            total_xp,
            game_mode,
            inventory,
            selected_hotbar,
            dimension,
            stats,
            bed_spawn,
            advancements,
            advancement_progress,
        })
    }
}

fn parse_dimension_name(name: &str) -> crate::world::worldgen::DimensionId {
    match name {
        "minecraft:the_nether" => crate::world::worldgen::DimensionId::Nether,
        "minecraft:the_end" => crate::world::worldgen::DimensionId::End,
        _ => crate::world::worldgen::DimensionId::Overworld,
    }
}

fn parse_bed_spawn(root: &std::collections::BTreeMap<String, NbtTag>) -> Option<BedSpawn> {
    if let Some(NbtTag::Compound(bed)) = root.get("rad_bed_spawn") {
        let get_d = |k: &str| match bed.get(k) {
            Some(NbtTag::Double(v)) => Some(*v),
            _ => None,
        };
        let dimension = match bed.get("Dimension") {
            Some(NbtTag::String(s)) => parse_dimension_name(s),
            _ => crate::world::worldgen::DimensionId::Overworld,
        };
        return Some(BedSpawn {
            x: get_d("X")?,
            y: get_d("Y")?,
            z: get_d("Z")?,
            dimension,
        });
    }
    // Vanilla fallback: SpawnX/Y/Z ints + optional SpawnDimension.
    let get_i = |k: &str| match root.get(k) {
        Some(NbtTag::Int(v)) => Some(f64::from(*v)),
        _ => None,
    };
    let (x, y, z) = (get_i("SpawnX")?, get_i("SpawnY")?, get_i("SpawnZ")?);
    let dimension = match root.get("SpawnDimension") {
        Some(NbtTag::String(s)) => parse_dimension_name(s),
        _ => crate::world::worldgen::DimensionId::Overworld,
    };
    Some(BedSpawn {
        x: x + 0.5,
        y: y + 1.0,
        z: z + 0.5,
        dimension,
    })
}

pub(super) fn format_vanilla_player_stats(stats: &PlayerStats) -> serde_json::Result<String> {
    serde_json::to_string_pretty(&serde_json::json!({
        "stats": {
            "minecraft:custom": {
                "radbyte:blocks_broken": stats.blocks_broken,
                "radbyte:blocks_placed": stats.blocks_placed,
                "radbyte:mobs_killed": stats.mobs_killed
            }
        },
        "DataVersion": 5023
    }))
}

pub(super) fn parse_vanilla_player_stats(raw: &str) -> serde_json::Result<PlayerStats> {
    let val: serde_json::Value = serde_json::from_str(raw)?;
    let custom = val
        .get("stats")
        .and_then(|s| s.get("minecraft:custom"))
        .and_then(|c| c.as_object());
    Ok(PlayerStats {
        blocks_broken: custom
            .and_then(|c| c.get("radbyte:blocks_broken"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        blocks_placed: custom
            .and_then(|c| c.get("radbyte:blocks_placed"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        mobs_killed: custom
            .and_then(|c| c.get("radbyte:mobs_killed"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
    })
}

pub(super) fn decode_client_view_distance(payload: &[u8]) -> Option<i32> {
    use rad_core::types::Decode as _;
    let mut slice = payload;
    let _locale = String::decode(&mut slice).ok()?;
    let vd = u8::decode(&mut slice).ok()? as i8;
    Some(i32::from(vd).clamp(2, 32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rad_core::nbt::NbtTag;
    use std::collections::BTreeMap;

    fn synthetic_registries() -> crate::registries::Version26_3Registries {
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider());
        crate::registries::Version26_3Registries::from_provider(provider, true)
            .expect("synthetic registries")
    }

    fn compound(entries: impl IntoIterator<Item = (&'static str, NbtTag)>) -> NbtTag {
        NbtTag::Compound(
            entries
                .into_iter()
                .map(|(key, tag)| (key.to_owned(), tag))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    #[test]
    fn merge_into_nbt_preserves_unowned_player_tags() {
        let regs = synthetic_registries();
        let item_id = regs.item_by_name("minecraft:cobblestone").unwrap_or(1);
        let mut inventory_item = BTreeMap::new();
        inventory_item.insert("Slot".to_owned(), NbtTag::Byte(0));
        inventory_item.insert(
            "id".to_owned(),
            NbtTag::String("minecraft:cobblestone".to_owned()),
        );
        inventory_item.insert("count".to_owned(), NbtTag::Int(1));
        inventory_item.insert(
            "unknown_item_field".to_owned(),
            NbtTag::String("keep".into()),
        );

        let attributes = NbtTag::List(vec![compound([
            (
                "Name",
                NbtTag::String("minecraft:generic.max_health".into()),
            ),
            ("Base", NbtTag::Double(20.0)),
        ])]);
        let effects = NbtTag::List(vec![compound([
            ("id", NbtTag::String("minecraft:speed".into())),
            ("duration", NbtTag::Int(120)),
        ])]);
        let ender_chest = NbtTag::List(vec![NbtTag::Compound(inventory_item.clone())]);
        let existing = compound([
            (
                "Pos",
                NbtTag::List(vec![
                    NbtTag::Double(1.0),
                    NbtTag::Double(2.0),
                    NbtTag::Double(3.0),
                ]),
            ),
            ("Attributes", attributes.clone()),
            ("active_effects", effects.clone()),
            ("EnderChestInventory", ender_chest.clone()),
            (
                "Inventory",
                NbtTag::List(vec![NbtTag::Compound(inventory_item)]),
            ),
            ("custom_root", NbtTag::Int(7)),
            // Values this save no longer writes must be removed.
            (
                "rad_advancements",
                NbtTag::List(vec![NbtTag::String("minecraft:story/root".into())]),
            ),
            ("SpawnX", NbtTag::Int(9)),
        ]);

        let mut data = SavedPlayerData::from_nbt(&existing, &regs).expect("decode known fields");
        data.x = 42.5;
        // Owned state that is now empty must not linger in the merged record.
        data.advancements.clear();
        data.bed_spawn = None;
        let merged = data.merge_into_nbt(&existing, &regs);
        let NbtTag::Compound(root) = &merged else {
            panic!("merged record must be a compound");
        };

        assert_eq!(root.get("Attributes"), Some(&attributes));
        assert_eq!(root.get("active_effects"), Some(&effects));
        assert_eq!(root.get("EnderChestInventory"), Some(&ender_chest));
        assert_eq!(root.get("custom_root"), Some(&NbtTag::Int(7)));
        assert_eq!(
            root.get("Pos"),
            Some(&NbtTag::List(vec![
                NbtTag::Double(42.5),
                NbtTag::Double(2.0),
                NbtTag::Double(3.0),
            ])),
            "owned tag must be updated"
        );
        assert!(!root.contains_key("rad_advancements"));
        assert!(!root.contains_key("SpawnX"));

        // The merged record still decodes with all owned state intact.
        let reloaded = SavedPlayerData::from_nbt(&merged, &regs).expect("merged record decodes");
        assert!((reloaded.x - 42.5).abs() < f64::EPSILON);
        assert_eq!(reloaded.inventory[36].item_id, item_id);
    }

    #[test]
    fn merge_into_nbt_roundtrips_repeated_saves_without_growth() {
        let regs = synthetic_registries();
        let mut data = SavedPlayerData {
            x: 5.0,
            y: 70.0,
            z: -2.0,
            ..Default::default()
        };
        let first = data.merge_into_nbt(&NbtTag::Compound(BTreeMap::new()), &regs);
        data.x = 6.0;
        let second = data.merge_into_nbt(&first, &regs);
        let third = data.merge_into_nbt(&second, &regs);
        assert_eq!(second, third, "idempotent once player state stops changing");
        let NbtTag::Compound(root) = &third else {
            panic!("compound");
        };
        assert_eq!(
            root.get("Pos"),
            Some(&NbtTag::List(vec![
                NbtTag::Double(6.0),
                NbtTag::Double(70.0),
                NbtTag::Double(-2.0),
            ]))
        );
    }

    #[test]
    fn merge_into_non_compound_falls_back_to_fresh_record() {
        let regs = synthetic_registries();
        let data = SavedPlayerData::default();
        assert_eq!(
            data.merge_into_nbt(&NbtTag::Int(1), &regs),
            data.to_nbt(&regs)
        );
    }

    #[test]
    fn stats_and_advancements_stay_separate_json_records() {
        let stats = PlayerStats {
            blocks_broken: 3,
            blocks_placed: 2,
            mobs_killed: 1,
        };
        let json = format_vanilla_player_stats(&stats).expect("format stats");
        assert_eq!(
            parse_vanilla_player_stats(&json).expect("parse stats"),
            stats
        );
    }
}
