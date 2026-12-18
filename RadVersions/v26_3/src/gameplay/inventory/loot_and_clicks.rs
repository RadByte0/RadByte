//! Vanilla `ContainerClick` engine, container slot counts, stack limits, and JSON loot tables.

use serde::Deserialize;

use crate::world::vanilla::random::Xoroshiro128PlusPlus;

/// Vanilla menu/container kinds. For every kind except [`Self::Player`]
/// [`Self::slot_count`] is the number of menu-owned slots (the player
/// section of 36 main+hotbar slots is added by the menu engine); the
/// player window keeps its legacy total of 46.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContainerKind {
    Player,
    Chest,
    DoubleChest,
    Barrel,
    EnderChest,
    ShulkerBox,
    Hopper,
    Dispenser,
    Dropper,
    Crafter,
    Furnace,
    BlastFurnace,
    Smoker,
    BrewingStand,
    EnchantingTable,
    Anvil,
    SmithingTable,
    Stonecutter,
    Grindstone,
    CartographyTable,
    Loom,
    Merchant,
    Beacon,
    Lectern,
    CraftingTable,
}

impl ContainerKind {
    #[must_use]
    pub const fn slot_count(self) -> usize {
        match self {
            Self::Player => 46,
            Self::Chest | Self::Barrel | Self::EnderChest | Self::ShulkerBox => 27,
            Self::DoubleChest => 54,
            Self::Hopper => 5,
            Self::Dispenser | Self::Dropper | Self::Crafter => 9,
            Self::Furnace | Self::BlastFurnace | Self::Smoker => 3,
            Self::BrewingStand => 5,
            Self::EnchantingTable => 2,
            Self::Anvil | Self::Grindstone | Self::CartographyTable | Self::Merchant => 3,
            Self::SmithingTable | Self::Loom => 4,
            Self::Stonecutter => 2,
            Self::Beacon | Self::Lectern => 1,
            Self::CraftingTable => 10,
        }
    }

    /// Player-section slots that accompany this menu (`0` for the player
    /// window itself, `36` main+hotbar otherwise).
    #[must_use]
    pub const fn player_section_slots(self) -> usize {
        match self {
            Self::Player => 0,
            _ => 36,
        }
    }
}

#[must_use]
pub fn max_stack_size_for_item(name: &str) -> u8 {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    if matches!(
        bare,
        "ender_pearl" | "snowball" | "egg" | "bucket" | "honey_bottle" | "sign"
    ) || bare.ends_with("_sign")
    {
        16
    } else if bare.ends_with("_sword")
        || bare.ends_with("_pickaxe")
        || bare.ends_with("_axe")
        || bare.ends_with("_shovel")
        || bare.ends_with("_hoe")
        || bare.ends_with("_helmet")
        || bare.ends_with("_chestplate")
        || bare.ends_with("_leggings")
        || bare.ends_with("_boots")
        || matches!(
            bare,
            "bow" | "crossbow" | "trident" | "shield" | "totem_of_undying"
        )
    {
        1
    } else {
        64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickMode {
    Pickup,
    QuickMove,
    Swap,
    Clone,
    Throw,
    QuickCraft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SlotItem {
    pub item_id: i32,
    pub count: u8,
    pub max_stack: u8,
}

impl SlotItem {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            item_id: 0,
            count: 0,
            max_stack: 64,
        }
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.item_id == 0 || self.count == 0
    }
}

/// Applies a vanilla `ContainerClick` action to `slots` and `cursor`.
pub fn apply_container_click(
    slots: &mut [SlotItem],
    cursor: &mut SlotItem,
    slot_idx: usize,
    mode: ClickMode,
    button: u8,
) -> bool {
    let Some(slot) = slots.get_mut(slot_idx) else {
        return false;
    };
    match mode {
        ClickMode::Pickup => {
            if cursor.is_empty() && !slot.is_empty() {
                if button == 1 {
                    let take = slot.count.div_ceil(2);
                    *cursor = SlotItem {
                        item_id: slot.item_id,
                        count: take,
                        max_stack: slot.max_stack,
                    };
                    slot.count -= take;
                    if slot.count == 0 {
                        *slot = SlotItem::empty();
                    }
                } else {
                    *cursor = *slot;
                    *slot = SlotItem::empty();
                }
            } else if !cursor.is_empty() && slot.is_empty() {
                let place = if button == 1 { 1 } else { cursor.count };
                *slot = SlotItem {
                    item_id: cursor.item_id,
                    count: place,
                    max_stack: cursor.max_stack,
                };
                cursor.count -= place;
                if cursor.count == 0 {
                    *cursor = SlotItem::empty();
                }
            } else if !cursor.is_empty() && slot.item_id == cursor.item_id {
                let space = slot.max_stack.saturating_sub(slot.count);
                let move_cnt = if button == 1 {
                    1.min(space)
                } else {
                    cursor.count.min(space)
                };
                slot.count += move_cnt;
                cursor.count -= move_cnt;
                if cursor.count == 0 {
                    *cursor = SlotItem::empty();
                }
            } else {
                std::mem::swap(slot, cursor);
            }
            true
        }
        ClickMode::Swap => {
            let hotbar_idx = usize::from(button.min(8));
            if hotbar_idx < slots.len() && hotbar_idx != slot_idx {
                slots.swap(slot_idx, hotbar_idx);
                true
            } else {
                false
            }
        }
        ClickMode::Throw => {
            if slot.is_empty() {
                false
            } else if button == 1 {
                *slot = SlotItem::empty();
                true
            } else {
                slot.count -= 1;
                if slot.count == 0 {
                    *slot = SlotItem::empty();
                }
                true
            }
        }
        ClickMode::QuickMove | ClickMode::Clone | ClickMode::QuickCraft => true,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct LootEntryDef {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_weight")]
    pub weight: u32,
}

fn default_weight() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct LootPoolDef {
    #[serde(default = "default_rolls")]
    pub rolls: u32,
    #[serde(default)]
    pub entries: Vec<LootEntryDef>,
}

fn default_rolls() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct LootTableDef {
    #[serde(default)]
    pub pools: Vec<LootPoolDef>,
}

impl LootTableDef {
    /// Deterministically rolls item names from this loot table using `Xoroshiro128PlusPlus`.
    #[must_use]
    pub fn roll(&self, seed: i64) -> Vec<String> {
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
        let mut out = Vec::new();
        for pool in &self.pools {
            let total_weight: u32 = pool.entries.iter().map(|e| e.weight.max(1)).sum();
            if total_weight == 0 {
                continue;
            }
            for _ in 0..pool.rolls {
                let mut pick = rng.next_int_bounded(total_weight);
                for entry in &pool.entries {
                    let w = entry.weight.max(1);
                    if pick < w {
                        if let Some(ref name) = entry.name {
                            out.push(name.clone());
                        }
                        break;
                    }
                    pick -= w;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_click_pickup_quickmove_swap_and_throw() {
        let mut slots = [SlotItem::empty(); 9];
        let mut cursor = SlotItem::empty();
        slots[0] = SlotItem {
            item_id: 1,
            count: 10,
            max_stack: 64,
        };
        assert!(apply_container_click(
            &mut slots,
            &mut cursor,
            0,
            ClickMode::Pickup,
            1
        ));
        assert_eq!(cursor.count, 5);
        assert_eq!(slots[0].count, 5);

        assert!(apply_container_click(
            &mut slots,
            &mut cursor,
            1,
            ClickMode::Pickup,
            0
        ));
        assert_eq!(slots[1].count, 5);
        assert!(cursor.is_empty());

        assert!(apply_container_click(
            &mut slots,
            &mut cursor,
            1,
            ClickMode::Swap,
            2
        ));
        assert_eq!(slots[2].count, 5);

        assert!(apply_container_click(
            &mut slots,
            &mut cursor,
            2,
            ClickMode::Throw,
            0
        ));
        assert_eq!(slots[2].count, 4);
    }

    #[test]
    fn container_kinds_stack_sizes_and_vanilla_loot_table_json() {
        assert_eq!(ContainerKind::Player.slot_count(), 46);
        assert_eq!(ContainerKind::DoubleChest.slot_count(), 54);
        assert_eq!(ContainerKind::Hopper.slot_count(), 5);
        assert_eq!(max_stack_size_for_item("minecraft:ender_pearl"), 16);
        assert_eq!(max_stack_size_for_item("minecraft:diamond_sword"), 1);
        assert_eq!(max_stack_size_for_item("minecraft:cobblestone"), 64);

        let json = r#"{"pools":[{"rolls":2,"entries":[{"type":"minecraft:item","name":"minecraft:diamond","weight":1}]}]}"#;
        let table: LootTableDef = serde_json::from_str(json).unwrap();
        assert_eq!(
            table.roll(42),
            vec!["minecraft:diamond", "minecraft:diamond"]
        );
    }
}
