//! Player inventory, hotbar, crafting grid, container sync, and item-block mappings.

pub mod anvil;
pub mod brewing;
pub mod enchanting;
#[allow(missing_docs, dead_code)]
pub mod loot_and_clicks;
pub mod menu;
pub mod recipes;
pub mod registry;
pub mod shulker;
#[allow(missing_docs, dead_code)]
pub mod vanilla_recipes;
pub mod workstations;

pub use recipes::{DataPackRecipe, load_custom_recipes_from_dir, match_custom_recipe};
pub use registry::RecipeRegistry;

use std::sync::Arc;

use rad_core::packet::play::{
    ContainerSetContent, ContainerSetContentStacks, ItemComponentPatch, ItemStack, SimpleSlot,
};
use rad_core::types::VarInt;

use crate::registries::{ItemIds, Version26_3Registries};

/// Standard player inventory slot count (`46` slots in MC 1.21+ / 26.3).
pub const PLAYER_INVENTORY_SLOTS: usize = 46;
/// Hotbar start index in `ContainerSetContent` for window `0`.
pub const HOTBAR_START_SLOT: usize = 36;
/// Window ID for an open 3x3 Crafting Table screen.
pub const CRAFTING_WINDOW_ID: i32 = 2;
/// Window ID for an open Furnace screen.
pub const FURNACE_WINDOW_ID: i32 = 3;
/// Window ID for an open Merchant (villager trade) screen. Slots are
/// `0`/`1` = trade inputs, `2` = trade output preview, `3..=38` =
/// player main + hotbar (`slots[9..45]`).
pub const MERCHANT_WINDOW_ID: i32 = 9;

/// Per-player inventory state.
#[derive(Debug, Clone)]
pub struct PlayerInventory {
    /// All 46 inventory slots (`0` = 2x2 craft result, `1..=4` = 2x2 grid, `9..=35` = main, `36..=44` = hotbar).
    pub slots: Vec<SimpleSlot>,
    /// Per-slot item data component patches (`46` entries).
    pub slot_components: Vec<ItemComponentPatch>,
    /// Transient 3x3 Crafting Table window slots (`0` = result, `1..=9` = 3x3 grid).
    pub craft3x3: [SimpleSlot; 10],
    /// Custom recipes loaded from `<world_dir>/datapacks/recipes/*.json`.
    ///
    /// Shared `Arc` (plan 8.16): assigning the server-wide recipe set is a
    /// refcount bump, not a deep clone of every recipe.
    pub custom_recipes: Arc<Vec<DataPackRecipe>>,
    /// Vanilla recipe registry (seeded by default; replaced at startup via
    /// [`PlayerInventory::set_recipes`] with datapack/jar-loaded data).
    pub recipes: Arc<RecipeRegistry>,
    /// Contents of closed shulker boxes, keyed by the inventory slot holding
    /// the box item. See `shulker` module for the single-owner invariant.
    pub shulker_boxes: std::collections::HashMap<usize, shulker::ShulkerBoxState>,
    /// Item currently carried on the cursor.
    pub carried: SimpleSlot,
    /// Data components on the carried cursor item.
    pub carried_components: ItemComponentPatch,
    /// Selected hotbar index (`0..=8`).
    pub selected_hotbar: u8,
    /// Monotonic container state ID.
    pub state_id: i32,
    /// Resolved 26.3 registries used for item/block lookups and crafting.
    pub registries: Arc<Version26_3Registries>,
}

impl PlayerInventory {
    /// Creates a new [`PlayerInventory`] backed by `registries`.
    #[must_use]
    pub fn new_with_registries(registries: Arc<Version26_3Registries>) -> Self {
        let mut slots = vec![SimpleSlot::default(); PLAYER_INVENTORY_SLOTS];
        // Starter building & crafting resources in hotbar slots 0..=4
        slots[HOTBAR_START_SLOT] = SimpleSlot {
            count: 64,
            item_id: 1, // stone
        };
        slots[HOTBAR_START_SLOT + 1] = SimpleSlot {
            count: 64,
            item_id: 54, // grass_block (777)
        };
        slots[HOTBAR_START_SLOT + 2] = SimpleSlot {
            count: 64,
            item_id: 55, // dirt (777)
        };
        slots[HOTBAR_START_SLOT + 3] = SimpleSlot {
            count: 64,
            item_id: 62, // cobblestone (777)
        };
        slots[HOTBAR_START_SLOT + 4] = SimpleSlot {
            count: 16,
            item_id: registries.items.oak_planks, // oak_planks for 2x2/3x3 crafting
        };
        Self {
            slots,
            slot_components: vec![ItemComponentPatch::default(); PLAYER_INVENTORY_SLOTS],
            craft3x3: [SimpleSlot::default(); 10],
            custom_recipes: Arc::new(Vec::new()),
            recipes: Arc::new(RecipeRegistry::seeded()),
            shulker_boxes: std::collections::HashMap::new(),
            carried: SimpleSlot::default(),
            carried_components: ItemComponentPatch::default(),
            selected_hotbar: 0,
            state_id: 1,
            registries,
        }
    }
}

impl PlayerInventory {
    /// Replaces the vanilla recipe registry (startup/datapack reload).
    /// Bumps `state_id` so in-flight clicks holding the old id are rejected.
    pub fn set_recipes(&mut self, recipes: Arc<RecipeRegistry>) {
        self.recipes = recipes;
        self.state_id = self.state_id.wrapping_add(1);
        self.update_craft_result();
        self.update_craft3x3_result();
    }

    fn check_state(&self, expected: Option<i32>) -> Result<(), ()> {
        match expected {
            Some(state_id) if state_id != self.state_id => Err(()),
            _ => Ok(()),
        }
    }

    fn grid_names(&self, slots: &[SimpleSlot], width: usize, height: usize) -> Vec<Option<String>> {
        slots
            .iter()
            .take(width * height)
            .map(|s| {
                if is_empty(*s) {
                    None
                } else {
                    self.registries
                        .item_name_by_id(s.item_id)
                        .map(ToOwned::to_owned)
                }
            })
            .collect()
    }

    fn registry_craft_result(
        &self,
        slots: &[SimpleSlot],
        width: usize,
        height: usize,
    ) -> SimpleSlot {
        let names = self.grid_names(slots, width, height);
        // Unresolvable item ids in a grid yield no vanilla match (never guess).
        if names
            .iter()
            .zip(slots.iter())
            .any(|(n, s)| n.is_none() && !is_empty(*s))
        {
            return SimpleSlot::default();
        }
        match self.recipes.match_crafting(&names, width, height) {
            Some((result_name, count)) => match self.registries.item_by_name(&result_name) {
                Some(item_id) if item_id > 0 && count > 0 => SimpleSlot { count, item_id },
                _ => SimpleSlot::default(),
            },
            None => SimpleSlot::default(),
        }
    }

    /// Updates the selected hotbar slot (`0..=8`).
    pub fn set_selected_hotbar(&mut self, slot: i16) {
        if (0..=8).contains(&slot) {
            self.selected_hotbar = slot as u8;
        }
    }

    /// Applies `amount` durability damage to the currently held tool (if damageable and not `unbreakable`).
    /// Breaks the tool when `damage >= max_damage`, returning `(state_id, slot_idx, updated_slot)`.
    pub fn damage_held_tool(&mut self, amount: i32) -> Option<(i32, usize, SimpleSlot)> {
        if amount <= 0 {
            return None;
        }
        let idx = HOTBAR_START_SLOT + usize::from(self.selected_hotbar.min(8));
        let slot = self.slots.get(idx).copied()?;
        if slot.count <= 0 || slot.item_id <= 0 {
            return None;
        }
        let item_name = self.registries.item_name_by_id(slot.item_id)?;
        let default_max = tool_max_durability(item_name)?;
        let comp = self.slot_components.get_mut(idx)?;
        if comp.unbreakable {
            return None;
        }
        let max_dmg = comp.max_damage.unwrap_or(default_max).max(1);
        let new_dmg = comp.damage.unwrap_or(0).saturating_add(amount);
        if new_dmg >= max_dmg {
            self.slots[idx] = SimpleSlot::default();
            *comp = ItemComponentPatch::default();
        } else {
            comp.damage = Some(new_dmg);
            if comp.max_damage.is_none() {
                comp.max_damage = Some(max_dmg);
            }
        }
        self.state_id = self.state_id.wrapping_add(1);
        Some((self.state_id, idx, self.slots[idx]))
    }

    /// Returns the currently held main-hand item slot.
    #[must_use]
    pub fn held_item(&self) -> SimpleSlot {
        let idx = HOTBAR_START_SLOT + usize::from(self.selected_hotbar.min(8));
        self.slots.get(idx).copied().unwrap_or_default()
    }

    /// Executes an Anvil craft using `left_idx` and `right_idx` inventory slots, writing the result to `out_idx`.
    pub fn anvil_craft_slots(
        &mut self,
        left_idx: usize,
        right_idx: usize,
        out_idx: usize,
        rename_text: Option<&str>,
        xp: &mut crate::gameplay::xp::PlayerXpState,
        is_creative: bool,
    ) -> Result<i32, anvil::AnvilError> {
        self.anvil_craft_slots_checked(
            None,
            left_idx,
            right_idx,
            out_idx,
            rename_text,
            xp,
            is_creative,
        )
    }

    /// Like [`Self::anvil_craft_slots`] but rejects a stale `expected_state_id`
    /// (as [`anvil::AnvilError::InvalidInputs`], inputs untouched).
    #[allow(clippy::too_many_arguments)]
    pub fn anvil_craft_slots_checked(
        &mut self,
        expected_state_id: Option<i32>,
        left_idx: usize,
        right_idx: usize,
        out_idx: usize,
        rename_text: Option<&str>,
        xp: &mut crate::gameplay::xp::PlayerXpState,
        is_creative: bool,
    ) -> Result<i32, anvil::AnvilError> {
        if self.check_state(expected_state_id).is_err() {
            return Err(anvil::AnvilError::InvalidInputs);
        }
        if left_idx == right_idx
            || left_idx >= self.slots.len()
            || right_idx >= self.slots.len()
            || out_idx >= self.slots.len()
        {
            return Err(anvil::AnvilError::InvalidInputs);
        }

        let mut left = self.slots[left_idx];
        let mut left_comp = self.slot_components[left_idx].clone();
        let mut right = self.slots[right_idx];
        let mut right_comp = self.slot_components[right_idx].clone();

        let left_name = self.registries.item_name_by_id(left.item_id).unwrap_or("");
        let right_name = self.registries.item_name_by_id(right.item_id).unwrap_or("");
        let max_dur = self
            .registries
            .item_name_by_id(left.item_id)
            .and_then(tool_max_durability);
        let is_repair_material = anvil::is_repair_material(left_name, right_name);

        let (result, out_comp, cost) = anvil::apply_anvil_craft(
            &mut left,
            &mut left_comp,
            &mut right,
            &mut right_comp,
            rename_text,
            max_dur,
            is_repair_material,
            xp,
            is_creative,
        )?;

        self.slots[left_idx] = left;
        self.slot_components[left_idx] = left_comp;
        self.slots[right_idx] = right;
        self.slot_components[right_idx] = right_comp;
        self.slots[out_idx] = result;
        self.slot_components[out_idx] = out_comp;
        self.state_id = self.state_id.wrapping_add(1);
        Ok(cost)
    }

    /// Crafts a Stonecutter recipe from `input_idx` into `out_idx` for `selected_output` (e.g. `"minecraft:stone_slab"`).
    pub fn stonecutter_craft_slots(
        &mut self,
        input_idx: usize,
        out_idx: usize,
        selected_output: &str,
    ) -> Option<SimpleSlot> {
        self.stonecutter_craft_slots_inner(None, input_idx, out_idx, selected_output)
            .ok()
            .flatten()
    }

    /// Like [`Self::stonecutter_craft_slots`] but rejects a stale `expected_state_id`.
    #[allow(clippy::result_unit_err)]
    pub fn stonecutter_craft_slots_checked(
        &mut self,
        expected_state_id: i32,
        input_idx: usize,
        out_idx: usize,
        selected_output: &str,
    ) -> Result<Option<SimpleSlot>, ()> {
        self.stonecutter_craft_slots_inner(
            Some(expected_state_id),
            input_idx,
            out_idx,
            selected_output,
        )
    }

    fn stonecutter_craft_slots_inner(
        &mut self,
        expected_state_id: Option<i32>,
        input_idx: usize,
        out_idx: usize,
        selected_output: &str,
    ) -> Result<Option<SimpleSlot>, ()> {
        self.check_state(expected_state_id)?;
        if input_idx == out_idx || input_idx >= self.slots.len() || out_idx >= self.slots.len() {
            return Ok(None);
        }
        let mut input = self.slots[input_idx];
        let Some(input_name) = self.registries.item_name_by_id(input.item_id) else {
            return Ok(None);
        };
        let input_name = input_name.to_owned();
        let Some(def) = self
            .recipes
            .stonecutter_recipes(&input_name, Some(selected_output))
            .into_iter()
            .next()
            .cloned()
        else {
            return Ok(None);
        };
        let Some(out_id) = self.registries.item_by_name(&def.result) else {
            return Ok(None);
        };
        if input.count <= 0 {
            return Ok(None);
        }
        input.count -= 1;
        if input.count == 0 {
            input = SimpleSlot::default();
        }
        let out = SimpleSlot {
            count: def.result_count,
            item_id: out_id,
        };
        self.slots[input_idx] = input;
        if input.count == 0 {
            self.slot_components[input_idx] = ItemComponentPatch::default();
        }
        self.slots[out_idx] = out;
        self.slot_components[out_idx] = ItemComponentPatch::default();
        self.state_id = self.state_id.wrapping_add(1);
        Ok(Some(out))
    }

    /// Grindstone-combines the damaged items in `left_idx`/`right_idx` into
    /// `out_idx` (same item, summed remaining durability, prior work reset).
    pub fn grindstone_combine_slots(
        &mut self,
        left_idx: usize,
        right_idx: usize,
        out_idx: usize,
    ) -> Option<SimpleSlot> {
        self.grindstone_combine_slots_checked(None, left_idx, right_idx, out_idx)
            .ok()
            .flatten()
    }

    /// Like [`Self::grindstone_combine_slots`] but rejects a stale state id.
    #[allow(clippy::result_unit_err)]
    pub fn grindstone_combine_slots_checked(
        &mut self,
        expected_state_id: Option<i32>,
        left_idx: usize,
        right_idx: usize,
        out_idx: usize,
    ) -> Result<Option<SimpleSlot>, ()> {
        self.check_state(expected_state_id)?;
        if left_idx == right_idx
            || [left_idx, right_idx, out_idx]
                .iter()
                .any(|&i| i >= self.slots.len())
        {
            return Ok(None);
        }
        let left = self.slots[left_idx];
        let right = self.slots[right_idx];
        let max_dur = self
            .registries
            .item_name_by_id(left.item_id)
            .and_then(tool_max_durability);
        let Some((out, out_comp)) = workstations::grindstone_combine(
            left,
            &self.slot_components[left_idx],
            right,
            &self.slot_components[right_idx],
            max_dur,
        ) else {
            return Ok(None);
        };
        self.slots[left_idx] = SimpleSlot::default();
        self.slot_components[left_idx] = ItemComponentPatch::default();
        self.slots[right_idx] = SimpleSlot::default();
        self.slot_components[right_idx] = ItemComponentPatch::default();
        self.slots[out_idx] = out;
        self.slot_components[out_idx] = out_comp;
        self.state_id = self.state_id.wrapping_add(1);
        Ok(Some(out))
    }

    /// Applies an enchanting-table offer to `item_idx`, consuming lapis from
    /// `lapis_idx` and XP levels. Returns the application record (the
    /// enchantment component itself is RadCore-owned; see `enchanting`).
    #[allow(clippy::too_many_arguments, clippy::result_unit_err)]
    pub fn enchant_slots_checked(
        &mut self,
        expected_state_id: i32,
        item_idx: usize,
        lapis_idx: usize,
        offer: enchanting::EnchantOffer,
        xp: &mut crate::gameplay::xp::PlayerXpState,
        is_creative: bool,
    ) -> Result<enchanting::EnchantApplication, enchanting::EnchantError> {
        if expected_state_id != self.state_id
            || item_idx >= self.slots.len()
            || lapis_idx >= self.slots.len()
            || is_empty(self.slots[item_idx])
        {
            return Err(enchanting::EnchantError::LevelTooLow {
                required: offer.required_player_level,
                current: xp.level,
            });
        }
        let mut lapis = self.slots[lapis_idx].count;
        enchanting::apply_enchant_offer(offer, xp, &mut lapis, is_creative)?;
        if !is_creative {
            self.slots[lapis_idx].count = lapis;
            if lapis <= 0 {
                self.slots[lapis_idx] = SimpleSlot::default();
                self.slot_components[lapis_idx] = ItemComponentPatch::default();
            }
        }
        self.state_id = self.state_id.wrapping_add(1);
        Ok(enchanting::enchant_application(offer))
    }

    /// Upgrades a Diamond tool/armor in `base_idx` using `template_idx` and `addition_idx`, writing to `out_idx`.
    /// Matching goes through the single [`RecipeRegistry`] (transform and
    /// trim kinds; a trim keeps the base item and preserves its components).
    pub fn smithing_upgrade_slots(
        &mut self,
        template_idx: usize,
        base_idx: usize,
        addition_idx: usize,
        out_idx: usize,
    ) -> Option<SimpleSlot> {
        self.smithing_upgrade_slots_checked(None, template_idx, base_idx, addition_idx, out_idx)
            .ok()
            .flatten()
    }

    /// Like [`Self::smithing_upgrade_slots`] but rejects a stale state id.
    #[allow(clippy::result_unit_err)]
    pub fn smithing_upgrade_slots_checked(
        &mut self,
        expected_state_id: Option<i32>,
        template_idx: usize,
        base_idx: usize,
        addition_idx: usize,
        out_idx: usize,
    ) -> Result<Option<SimpleSlot>, ()> {
        self.check_state(expected_state_id)?;
        let indices = [template_idx, base_idx, addition_idx, out_idx];
        if indices.iter().any(|&i| i >= self.slots.len())
            || template_idx == base_idx
            || base_idx == addition_idx
            || template_idx == addition_idx
            || out_idx == template_idx
            || out_idx == base_idx
            || out_idx == addition_idx
        {
            return Ok(None);
        }
        let tmpl = self.slots[template_idx];
        let base = self.slots[base_idx];
        let add = self.slots[addition_idx];
        if tmpl.count <= 0 || base.count <= 0 || add.count <= 0 {
            return Ok(None);
        }
        let Some(tmpl_name) = self
            .registries
            .item_name_by_id(tmpl.item_id)
            .map(ToOwned::to_owned)
        else {
            return Ok(None);
        };
        let Some(base_name) = self
            .registries
            .item_name_by_id(base.item_id)
            .map(ToOwned::to_owned)
        else {
            return Ok(None);
        };
        let Some(add_name) = self
            .registries
            .item_name_by_id(add.item_id)
            .map(ToOwned::to_owned)
        else {
            return Ok(None);
        };

        let Some(def) = self
            .recipes
            .match_smithing(&tmpl_name, &base_name, &add_name)
            .cloned()
        else {
            return Ok(None);
        };
        let is_trim = def.kind == vanilla_recipes::VanillaRecipeKind::SmithingTrim;
        let result_name = if is_trim {
            base_name.clone()
        } else {
            def.result.clone()
        };
        let Some(result_id) = self.registries.item_by_name(&result_name) else {
            return Ok(None);
        };
        let mut out_comp = self.slot_components[base_idx].clone();
        if !is_trim {
            out_comp.max_damage = None;
        }

        self.slots[template_idx].count -= 1;
        if self.slots[template_idx].count == 0 {
            self.slots[template_idx] = SimpleSlot::default();
            self.slot_components[template_idx] = ItemComponentPatch::default();
        }
        self.slots[base_idx] = SimpleSlot::default();
        self.slot_components[base_idx] = ItemComponentPatch::default();
        self.slots[addition_idx].count -= 1;
        if self.slots[addition_idx].count == 0 {
            self.slots[addition_idx] = SimpleSlot::default();
            self.slot_components[addition_idx] = ItemComponentPatch::default();
        }
        let out_slot = SimpleSlot {
            count: 1,
            item_id: result_id,
        };
        self.slots[out_idx] = out_slot;
        self.slot_components[out_idx] = out_comp;
        self.state_id = self.state_id.wrapping_add(1);
        Ok(Some(out_slot))
    }

    /// Builds a [`ContainerSetContent`] packet for syncing the player inventory.
    #[must_use]
    pub fn to_container_set_content(&self) -> ContainerSetContent {
        ContainerSetContent {
            window_id: VarInt(0),
            state_id: VarInt(self.state_id),
            slots: self.slots.clone(),
            carried: self.carried,
        }
    }

    /// Builds a [`ContainerSetContentStacks`] packet for syncing player inventory with components.
    #[must_use]
    pub fn to_container_set_content_stacks(&self) -> ContainerSetContentStacks {
        let slots = self
            .slots
            .iter()
            .enumerate()
            .map(|(i, s)| ItemStack {
                count: s.count,
                item_id: s.item_id,
                components: self.slot_components.get(i).cloned().unwrap_or_default(),
            })
            .collect();
        ContainerSetContentStacks {
            window_id: VarInt(0),
            state_id: VarInt(self.state_id),
            slots,
            carried: ItemStack {
                count: self.carried.count,
                item_id: self.carried.item_id,
                components: self.carried_components.clone(),
            },
        }
    }

    /// Builds a [`ContainerSetContent`] packet for an open 27-slot chest window (`window_id >= 1`).
    #[allow(dead_code)]
    #[must_use]
    pub fn to_chest_container_set_content(
        &self,
        window_id: i32,
        chest_slots: &[SimpleSlot],
    ) -> ContainerSetContent {
        let mut slots = Vec::with_capacity(27 + 36);
        for i in 0..27 {
            slots.push(chest_slots.get(i).copied().unwrap_or_default());
        }
        // Chest screen appends main inventory (9..36) + hotbar (36..45)
        slots.extend_from_slice(&self.slots[9..45]);
        ContainerSetContent {
            window_id: VarInt(window_id),
            state_id: VarInt(self.state_id),
            slots,
            carried: self.carried,
        }
    }

    /// Builds a [`ContainerSetContentStacks`] packet for an open 27-slot chest window with full components.
    #[must_use]
    pub fn to_chest_container_set_content_stacks(
        &self,
        window_id: i32,
        chest_slots: &[SimpleSlot],
        chest_components: &[ItemComponentPatch],
    ) -> ContainerSetContentStacks {
        let mut slots = Vec::with_capacity(27 + 36);
        for i in 0..27 {
            let s = chest_slots.get(i).copied().unwrap_or_default();
            let c = if s.count > 0 {
                chest_components.get(i).cloned().unwrap_or_default()
            } else {
                ItemComponentPatch::default()
            };
            slots.push(ItemStack {
                count: s.count,
                item_id: s.item_id,
                components: c,
            });
        }
        for (idx, s) in self.slots[9..45].iter().enumerate() {
            let pidx = 9 + idx;
            let c = if s.count > 0 {
                self.slot_components.get(pidx).cloned().unwrap_or_default()
            } else {
                ItemComponentPatch::default()
            };
            slots.push(ItemStack {
                count: s.count,
                item_id: s.item_id,
                components: c,
            });
        }
        ContainerSetContentStacks {
            window_id: VarInt(window_id),
            state_id: VarInt(self.state_id),
            slots,
            carried: ItemStack {
                count: self.carried.count,
                item_id: self.carried.item_id,
                components: self.carried_components.clone(),
            },
        }
    }

    /// Builds a [`ContainerSetContent`] packet for an open 3x3 Crafting Table (`window_id == 2`).
    #[must_use]
    pub fn to_crafting_container_set_content(&self, window_id: i32) -> ContainerSetContent {
        let mut slots = Vec::with_capacity(10 + 36);
        slots.extend_from_slice(&self.craft3x3);
        slots.extend_from_slice(&self.slots[9..45]);
        ContainerSetContent {
            window_id: VarInt(window_id),
            state_id: VarInt(self.state_id),
            slots,
            carried: self.carried,
        }
    }

    /// Builds a [`ContainerSetContent`] packet for an open Furnace (`window_id == 3`).
    #[must_use]
    pub fn to_furnace_container_set_content(
        &self,
        window_id: i32,
        input: SimpleSlot,
        fuel: SimpleSlot,
        output: SimpleSlot,
    ) -> ContainerSetContent {
        let mut slots = Vec::with_capacity(3 + 36);
        slots.push(input);
        slots.push(fuel);
        slots.push(output);
        slots.extend_from_slice(&self.slots[9..45]);
        ContainerSetContent {
            window_id: VarInt(window_id),
            state_id: VarInt(self.state_id),
            slots,
            carried: self.carried,
        }
    }

    /// Builds a [`ContainerSetContent`] packet for an open Merchant
    /// screen (`window_id == MERCHANT_WINDOW_ID`): the three trade
    /// slots (`input A`, `input B`, `output`) plus player inventory.
    /// `take_slots` is the session's slot trio (inputs are the player's
    /// placed payment stacks, output is the matched offer's sell stack
    /// or empty).
    #[must_use]
    pub fn to_merchant_container_set_content(
        &self,
        window_id: i32,
        merchant_slots: [SimpleSlot; 3],
    ) -> ContainerSetContent {
        let mut slots = Vec::with_capacity(3 + 36);
        slots.extend_from_slice(&merchant_slots);
        slots.extend_from_slice(&self.slots[9..45]);
        ContainerSetContent {
            window_id: VarInt(window_id),
            state_id: VarInt(self.state_id),
            slots,
            carried: self.carried,
        }
    }

    /// Resolves one cooking step through the [`RecipeRegistry`]: returns the
    /// output stack and awarded experience for `input` under `method`.
    /// This is the inventory-side bridge; `world/sim/furnace.rs` adoption is
    /// coordinator wiring (its current table is byte-identical in coverage to
    /// the seeded registry — asserted in tests).
    #[must_use]
    pub fn cooking_result(
        &self,
        method: registry::CookingMethod,
        input: SimpleSlot,
    ) -> Option<(SimpleSlot, f32)> {
        if is_empty(input) {
            return None;
        }
        let name = self.registries.item_name_by_id(input.item_id)?;
        let def = self.recipes.match_cooking(method, name)?;
        let out_id = self.registries.item_by_name(&def.result)?;
        Some((
            SimpleSlot {
                count: def.result_count,
                item_id: out_id,
            },
            def.experience,
        ))
    }

    /// Processes a click on an open Furnace window (`0`=input, `1`=fuel, `2`=output, `3..=38`=player).
    /// Returns `Ok(true)` if the furnace slots were modified.
    #[allow(clippy::result_unit_err)]
    pub fn apply_furnace_click(
        &mut self,
        state_id: i32,
        slot: i16,
        button: i8,
        mode: i32,
        furnace_slots: &mut [SimpleSlot; 3],
    ) -> Result<bool, ()> {
        if state_id != self.state_id {
            return Err(());
        }
        if !matches!(mode, 0..=2)
            || (mode != 2 && !matches!(button, 0 | 1))
            || !stack_is_sane(self.carried)
            || furnace_slots.iter().any(|s| !stack_is_sane(*s))
        {
            return Err(());
        }
        let Ok(slot_idx) = usize::try_from(slot) else {
            return Err(());
        };
        if slot_idx >= 3 + 36 {
            return Err(());
        }
        let mut modified = false;
        if mode == 1 {
            if slot_idx < 3 {
                let item = furnace_slots[slot_idx];
                if !is_empty(item) && self.insert_into_player_main_or_hotbar(item) {
                    furnace_slots[slot_idx] = SimpleSlot::default();
                    modified = true;
                    self.state_id = self.state_id.wrapping_add(1);
                }
            } else {
                let pidx = 9 + (slot_idx - 3);
                let item = self.slots[pidx];
                if !is_empty(item) {
                    // Try fuel slot if it's fuel, else input slot
                    let target = if crate::world::sim::FurnaceEntity::fuel_ticks_with(
                        item.item_id,
                        self.registries.provider().as_ref(),
                    )
                    .is_some()
                        && is_empty(furnace_slots[1])
                    {
                        1
                    } else {
                        0
                    };
                    if is_empty(furnace_slots[target]) {
                        furnace_slots[target] = item;
                        self.slots[pidx] = SimpleSlot::default();
                        modified = true;
                        self.state_id = self.state_id.wrapping_add(1);
                    } else if furnace_slots[target].item_id == item.item_id
                        && furnace_slots[target].count < 64
                    {
                        let add = (64 - furnace_slots[target].count).min(item.count);
                        furnace_slots[target].count += add;
                        self.slots[pidx].count -= add;
                        if self.slots[pidx].count <= 0 {
                            self.slots[pidx] = SimpleSlot::default();
                        }
                        modified = true;
                        self.state_id = self.state_id.wrapping_add(1);
                    }
                }
            }
            return Ok(modified);
        }
        if mode == 0 {
            if slot_idx < 3 {
                let before = furnace_slots[slot_idx];
                if slot_idx == 2 {
                    // Output slot: only take items out, never place into output
                    if !is_empty(before)
                        && (is_empty(self.carried)
                            || (self.carried.item_id == before.item_id
                                && self.carried.count + before.count <= 64))
                    {
                        if is_empty(self.carried) {
                            self.carried = before;
                        } else {
                            self.carried.count += before.count;
                        }
                        furnace_slots[2] = SimpleSlot::default();
                        modified = true;
                    }
                } else {
                    apply_pickup_or_place(&mut furnace_slots[slot_idx], &mut self.carried, button);
                    modified = furnace_slots[slot_idx] != before;
                }
            } else {
                let pidx = 9 + (slot_idx - 3);
                apply_pickup_or_place(&mut self.slots[pidx], &mut self.carried, button);
            }
            self.state_id = self.state_id.wrapping_add(1);
        } else if mode == 2
            && let Some(swap_idx) = hotbar_swap_target(button)
        {
            if slot_idx < 3 {
                if slot_idx != 2 || is_empty(self.slots[swap_idx]) {
                    std::mem::swap(&mut furnace_slots[slot_idx], &mut self.slots[swap_idx]);
                    modified = true;
                }
            } else {
                let pidx = 9 + (slot_idx - 3);
                self.slots.swap(pidx, swap_idx);
            }
            self.state_id = self.state_id.wrapping_add(1);
        }
        Ok(modified)
    }

    /// Returns unconsumed items in the 3x3 Crafting Table grid back to player inventory.
    pub fn close_craft3x3(&mut self) {
        for idx in 1..=9 {
            let item = self.craft3x3[idx];
            if !is_empty(item) {
                let _ = self.insert_into_player_main_or_hotbar(item);
                self.craft3x3[idx] = SimpleSlot::default();
            }
        }
        self.craft3x3[0] = SimpleSlot::default();
        self.state_id = self.state_id.wrapping_add(1);
    }

    /// Recomputes 3x3 Crafting Table output (`craft3x3[0]`) from grid `craft3x3[1..=9]`.
    ///
    /// Vanilla recipes resolve through the single [`RecipeRegistry`] (seeded
    /// fallback covers the former hard-coded oak-tier patterns, including
    /// mirrored shaped recipes and sub-grid placement). The RadByte custom
    /// datapack layer (`custom_recipes`) is consulted afterwards.
    pub fn update_craft3x3_result(&mut self) {
        let mut result = self.registry_craft_result(&self.craft3x3[1..=9], 3, 3);
        if is_empty(result) && !self.custom_recipes.is_empty() {
            let grid: [SimpleSlot; 9] = self.craft3x3[1..=9].try_into().unwrap_or_default();
            result = match_custom_recipe(&grid, &self.custom_recipes);
        }
        self.craft3x3[0] = result;
    }

    fn consume_craft3x3_ingredients(&mut self) {
        PlayerInventory::consume_craft_slice(&mut self.craft3x3[1..=9]);
    }

    /// Recomputes 2x2 crafting output (slot `0`) from crafting grid slots `1..=4`
    /// through the single [`RecipeRegistry`].
    pub fn update_craft_result(&mut self) {
        let result = self.registry_craft_result(&self.slots[1..=4], 2, 2);
        self.slots[0] = result;
    }

    /// Applies an authoritative `ContainerClick` to player inventory or an open 27-slot chest.
    ///
    /// Returns `Ok(changed_chest)` if valid, or `Err(())` when `state_id` / bounds fail.
    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::result_unit_err)]
    pub fn apply_container_click(
        &mut self,
        window_id: i32,
        expected_state_id: i32,
        slot: i16,
        button: i8,
        mode: i32,
        open_chest: Option<&mut Vec<SimpleSlot>>,
    ) -> Result<bool, ()> {
        self.apply_container_click_with_components(
            window_id,
            expected_state_id,
            slot,
            button,
            mode,
            open_chest.map(|c| (c, None)),
        )
    }

    /// Applies an authoritative `ContainerClick` while preserving [`ItemComponentPatch`] metadata.
    #[allow(clippy::result_unit_err)]
    pub fn apply_container_click_with_components(
        &mut self,
        window_id: i32,
        expected_state_id: i32,
        slot: i16,
        button: i8,
        mode: i32,
        open_chest: Option<(&mut Vec<SimpleSlot>, Option<&mut Vec<ItemComponentPatch>>)>,
    ) -> Result<bool, ()> {
        self.apply_container_click_with_drop(
            window_id,
            expected_state_id,
            slot,
            button,
            mode,
            open_chest,
        )
        .map(|(chest_modified, _)| chest_modified)
    }

    /// Applies an authoritative `ContainerClick`, returning `(chest_modified, dropped_stack)`.
    #[allow(clippy::result_unit_err)]
    pub fn apply_container_click_with_drop(
        &mut self,
        window_id: i32,
        expected_state_id: i32,
        slot: i16,
        button: i8,
        mode: i32,
        open_chest: Option<(&mut Vec<SimpleSlot>, Option<&mut Vec<ItemComponentPatch>>)>,
    ) -> Result<(bool, Option<ItemStack>), ()> {
        if expected_state_id != self.state_id {
            return Err(());
        }
        if !click_shape_valid(mode, button) {
            return Err(());
        }
        if !stack_is_sane(self.carried) || self.slots.iter().any(|s| !stack_is_sane(*s)) {
            return Err(());
        }
        if slot == -999 {
            // Clicking outside drops carried stack
            let mut dropped = None;
            if mode == 0 && !is_empty(self.carried) {
                if button == 1 {
                    dropped = Some(ItemStack {
                        item_id: self.carried.item_id,
                        count: 1,
                        components: self.carried_components.clone(),
                    });
                    self.carried.count -= 1;
                    if self.carried.count <= 0 {
                        self.carried = SimpleSlot::default();
                        self.carried_components = ItemComponentPatch::default();
                    }
                } else {
                    dropped = Some(ItemStack {
                        item_id: self.carried.item_id,
                        count: self.carried.count,
                        components: std::mem::take(&mut self.carried_components),
                    });
                    self.carried = SimpleSlot::default();
                }
                self.state_id = self.state_id.wrapping_add(1);
            }
            return Ok((false, dropped));
        }
        let Ok(slot_idx) = usize::try_from(slot) else {
            return Err(());
        };

        // Player 2x2 craft result slot (window 0, slot 0)
        if window_id == 0 && slot_idx == 0 {
            self.update_craft_result();
            let crafted = self.slots[0];
            if is_empty(crafted) {
                return Ok((false, None));
            }
            if mode == 1 {
                if self.insert_into_player_main_or_hotbar(crafted) {
                    self.consume_craft_ingredients();
                    self.update_craft_result();
                    self.state_id = self.state_id.wrapping_add(1);
                }
                return Ok((false, None));
            }
            if mode == 0
                && (is_empty(self.carried)
                    || (self.carried.item_id == crafted.item_id
                        && self.carried.count + crafted.count <= 64))
            {
                if is_empty(self.carried) {
                    self.carried = crafted;
                } else {
                    self.carried.count += crafted.count;
                }
                self.consume_craft_ingredients();
                self.update_craft_result();
                self.state_id = self.state_id.wrapping_add(1);
            }
            return Ok((false, None));
        }

        if window_id == CRAFTING_WINDOW_ID {
            if slot_idx >= 10 + 36 {
                return Err(());
            }
            if slot_idx == 0 {
                self.update_craft3x3_result();
                let crafted = self.craft3x3[0];
                if is_empty(crafted) {
                    return Ok((false, None));
                }
                if mode == 1 {
                    if self.insert_into_player_main_or_hotbar(crafted) {
                        self.consume_craft3x3_ingredients();
                        self.update_craft3x3_result();
                        self.state_id = self.state_id.wrapping_add(1);
                    }
                    return Ok((false, None));
                }
                if mode == 0
                    && (is_empty(self.carried)
                        || (self.carried.item_id == crafted.item_id
                            && self.carried.count + crafted.count <= 64))
                {
                    if is_empty(self.carried) {
                        self.carried = crafted;
                    } else {
                        self.carried.count += crafted.count;
                    }
                    self.consume_craft3x3_ingredients();
                    self.update_craft3x3_result();
                    self.state_id = self.state_id.wrapping_add(1);
                }
                return Ok((false, None));
            }
            if mode == 1 {
                if slot_idx < 10 {
                    let item = self.craft3x3[slot_idx];
                    if !is_empty(item) && self.insert_into_player_main_or_hotbar(item) {
                        self.craft3x3[slot_idx] = SimpleSlot::default();
                        self.update_craft3x3_result();
                        self.state_id = self.state_id.wrapping_add(1);
                    }
                } else {
                    let pidx = slot_idx - 10 + 9;
                    let item = self.slots[pidx];
                    if !is_empty(item) && insert_into_range(&mut self.craft3x3, 1..10, item) {
                        self.slots[pidx] = SimpleSlot::default();
                        self.update_craft3x3_result();
                        self.state_id = self.state_id.wrapping_add(1);
                    }
                }
                return Ok((false, None));
            }
            if mode == 0 {
                if slot_idx < 10 {
                    apply_pickup_or_place(&mut self.craft3x3[slot_idx], &mut self.carried, button);
                    self.update_craft3x3_result();
                } else {
                    let pidx = slot_idx - 10 + 9;
                    apply_pickup_or_place(&mut self.slots[pidx], &mut self.carried, button);
                }
                self.state_id = self.state_id.wrapping_add(1);
            } else if mode == 2
                && let Some(swap_idx) = hotbar_swap_target(button)
            {
                if slot_idx < 10 {
                    std::mem::swap(&mut self.craft3x3[slot_idx], &mut self.slots[swap_idx]);
                    self.update_craft3x3_result();
                } else {
                    let pidx = slot_idx - 10 + 9;
                    self.slots.swap(pidx, swap_idx);
                }
                self.state_id = self.state_id.wrapping_add(1);
            }
            return Ok((false, None));
        }

        let mut chest_modified = false;
        if window_id > 0 {
            let Some((chest, mut chest_comps)) = open_chest else {
                return Err(());
            };
            let chest_len = chest.len();
            if slot_idx >= chest_len + 36 || chest.iter().any(|s| !stack_is_sane(*s)) {
                return Err(());
            }
            if mode == 1 {
                // Shift-click between the container (0..chest_len) and the
                // player section (chest_len..chest_len + 36 -> slots 9..45).
                if slot_idx < chest_len {
                    let item = chest[slot_idx];
                    let comp = chest_comps
                        .as_deref()
                        .and_then(|cc| cc.get(slot_idx))
                        .cloned()
                        .unwrap_or_default();
                    if !is_empty(item)
                        && self.insert_into_player_main_or_hotbar_with_comp(item, comp)
                    {
                        chest[slot_idx] = SimpleSlot::default();
                        if let Some(cc) = chest_comps.as_deref_mut()
                            && let Some(c) = cc.get_mut(slot_idx)
                        {
                            *c = ItemComponentPatch::default();
                        }
                        chest_modified = true;
                        self.state_id = self.state_id.wrapping_add(1);
                    }
                } else {
                    let player_idx = 9 + (slot_idx - chest_len);
                    let item = self.slots[player_idx];
                    let comp = self
                        .slot_components
                        .get(player_idx)
                        .cloned()
                        .unwrap_or_default();
                    if !is_empty(item)
                        && insert_into_slice_with_comp(
                            chest,
                            chest_comps.as_deref_mut(),
                            item,
                            comp,
                        )
                    {
                        self.slots[player_idx] = SimpleSlot::default();
                        if let Some(c) = self.slot_components.get_mut(player_idx) {
                            *c = ItemComponentPatch::default();
                        }
                        chest_modified = true;
                        self.state_id = self.state_id.wrapping_add(1);
                    }
                }
                return Ok((chest_modified, None));
            }
            if mode == 0 {
                if slot_idx < chest_len {
                    chest_modified = true;
                    let mut dummy_comp = ItemComponentPatch::default();
                    let target_comp = chest_comps
                        .as_deref_mut()
                        .and_then(|cc| cc.get_mut(slot_idx))
                        .unwrap_or(&mut dummy_comp);
                    apply_pickup_or_place_with_comp(
                        &mut chest[slot_idx],
                        target_comp,
                        &mut self.carried,
                        &mut self.carried_components,
                        button,
                    );
                } else {
                    let pidx = 9 + (slot_idx - chest_len);
                    apply_pickup_or_place_with_comp(
                        &mut self.slots[pidx],
                        &mut self.slot_components[pidx],
                        &mut self.carried,
                        &mut self.carried_components,
                        button,
                    );
                }
                self.state_id = self.state_id.wrapping_add(1);
                return Ok((chest_modified, None));
            }
            if mode == 2
                && let Some(swap_idx) = hotbar_swap_target(button)
            {
                if slot_idx < chest_len {
                    std::mem::swap(&mut chest[slot_idx], &mut self.slots[swap_idx]);
                    if let Some(cc) = chest_comps
                        && let Some(c) = cc.get_mut(slot_idx)
                    {
                        std::mem::swap(c, &mut self.slot_components[swap_idx]);
                    }
                    chest_modified = true;
                } else {
                    let pidx = 9 + (slot_idx - chest_len);
                    self.slots.swap(pidx, swap_idx);
                    self.slot_components.swap(pidx, swap_idx);
                }
                self.state_id = self.state_id.wrapping_add(1);
                return Ok((chest_modified, None));
            }
            if mode == 6 && !is_empty(self.carried) && self.carried.count < 64 {
                chest_modified |= collect_matching_with_comp(
                    &mut self.carried,
                    &self.carried_components,
                    chest,
                    chest_comps.as_deref_mut().map(Vec::as_mut_slice),
                );
                collect_matching_with_comp(
                    &mut self.carried,
                    &self.carried_components,
                    &mut self.slots[9..45],
                    Some(&mut self.slot_components[9..45]),
                );
                self.state_id = self.state_id.wrapping_add(1);
                return Ok((chest_modified, None));
            }
            if mode == 4 {
                let mut dropped = None;
                if slot_idx < chest_len && !is_empty(chest[slot_idx]) {
                    let comp = chest_comps
                        .as_ref()
                        .and_then(|cc| cc.get(slot_idx))
                        .cloned()
                        .unwrap_or_default();
                    if button == 1 {
                        dropped = Some(ItemStack {
                            item_id: chest[slot_idx].item_id,
                            count: chest[slot_idx].count,
                            components: comp,
                        });
                        chest[slot_idx] = SimpleSlot::default();
                    } else {
                        dropped = Some(ItemStack {
                            item_id: chest[slot_idx].item_id,
                            count: 1,
                            components: comp,
                        });
                        chest[slot_idx].count -= 1;
                        if chest[slot_idx].count <= 0 {
                            chest[slot_idx] = SimpleSlot::default();
                        }
                    }
                    if is_empty(chest[slot_idx])
                        && let Some(cc) = chest_comps
                        && let Some(c) = cc.get_mut(slot_idx)
                    {
                        *c = ItemComponentPatch::default();
                    }
                    chest_modified = true;
                    self.state_id = self.state_id.wrapping_add(1);
                } else if slot_idx >= chest_len {
                    let pidx = 9 + (slot_idx - chest_len);
                    if !is_empty(self.slots[pidx]) {
                        let comp = self.slot_components[pidx].clone();
                        if button == 1 {
                            dropped = Some(ItemStack {
                                item_id: self.slots[pidx].item_id,
                                count: self.slots[pidx].count,
                                components: comp,
                            });
                            self.slots[pidx] = SimpleSlot::default();
                        } else {
                            dropped = Some(ItemStack {
                                item_id: self.slots[pidx].item_id,
                                count: 1,
                                components: comp,
                            });
                            self.slots[pidx].count -= 1;
                            if self.slots[pidx].count <= 0 {
                                self.slots[pidx] = SimpleSlot::default();
                            }
                        }
                        if is_empty(self.slots[pidx]) {
                            self.slot_components[pidx] = ItemComponentPatch::default();
                        }
                        self.state_id = self.state_id.wrapping_add(1);
                    }
                }
                return Ok((chest_modified, dropped));
            }
            return Ok((false, None));
        }

        // Player inventory window_id == 0, slot_idx in 1..46
        if slot_idx >= PLAYER_INVENTORY_SLOTS {
            return Err(());
        }
        if mode == 1 {
            let item = self.slots[slot_idx];
            if !is_empty(item) {
                let comp = self.slot_components[slot_idx].clone();
                let target_range = if (HOTBAR_START_SLOT..45).contains(&slot_idx) {
                    9..HOTBAR_START_SLOT
                } else {
                    HOTBAR_START_SLOT..45
                };
                if insert_into_range_with_comp(
                    &mut self.slots,
                    &mut self.slot_components,
                    target_range,
                    item,
                    comp,
                ) {
                    self.slots[slot_idx] = SimpleSlot::default();
                    self.slot_components[slot_idx] = ItemComponentPatch::default();
                }
                if (1..=4).contains(&slot_idx) {
                    self.update_craft_result();
                }
                self.state_id = self.state_id.wrapping_add(1);
            }
            return Ok((false, None));
        }
        if mode == 0 {
            apply_pickup_or_place_with_comp(
                &mut self.slots[slot_idx],
                &mut self.slot_components[slot_idx],
                &mut self.carried,
                &mut self.carried_components,
                button,
            );
            if (1..=4).contains(&slot_idx) {
                self.update_craft_result();
            }
            self.state_id = self.state_id.wrapping_add(1);
        } else if mode == 2
            && slot_idx >= 1
            && let Some(swap_idx) = hotbar_swap_target(button)
        {
            self.slots.swap(slot_idx, swap_idx);
            self.slot_components.swap(slot_idx, swap_idx);
            if (1..=4).contains(&slot_idx) || (1..=4).contains(&swap_idx) {
                self.update_craft_result();
            }
            self.state_id = self.state_id.wrapping_add(1);
        } else if mode == 6 && !is_empty(self.carried) && self.carried.count < 64 {
            collect_matching_with_comp(
                &mut self.carried,
                &self.carried_components,
                &mut self.slots[9..45],
                Some(&mut self.slot_components[9..45]),
            );
            self.state_id = self.state_id.wrapping_add(1);
        } else if mode == 4 && !is_empty(self.slots[slot_idx]) {
            let comp = self.slot_components[slot_idx].clone();
            let dropped = if button == 1 {
                let d = ItemStack {
                    item_id: self.slots[slot_idx].item_id,
                    count: self.slots[slot_idx].count,
                    components: comp,
                };
                self.slots[slot_idx] = SimpleSlot::default();
                d
            } else {
                let d = ItemStack {
                    item_id: self.slots[slot_idx].item_id,
                    count: 1,
                    components: comp,
                };
                self.slots[slot_idx].count -= 1;
                if self.slots[slot_idx].count <= 0 {
                    self.slots[slot_idx] = SimpleSlot::default();
                }
                d
            };
            if is_empty(self.slots[slot_idx]) {
                self.slot_components[slot_idx] = ItemComponentPatch::default();
            }
            if (1..=4).contains(&slot_idx) {
                self.update_craft_result();
            }
            self.state_id = self.state_id.wrapping_add(1);
            return Ok((false, Some(dropped)));
        }
        Ok((false, None))
    }

    fn consume_craft_slice(slots: &mut [SimpleSlot]) {
        for slot in slots {
            if slot.count > 0 {
                slot.count -= 1;
                if slot.count == 0 {
                    slot.item_id = 0;
                }
            }
        }
    }

    fn consume_craft_ingredients(&mut self) {
        Self::consume_craft_slice(&mut self.slots[1..=4]);
    }

    fn insert_into_player_main_or_hotbar(&mut self, item: SimpleSlot) -> bool {
        if item.count <= 0 || item.item_id <= 0 {
            return false;
        }
        // All-or-nothing across hotbar + main (offhand slot 45 and the
        // armor/craft slots are deliberately excluded): pre-check the
        // combined capacity before mutating anything, so a failed insert
        // leaves the inventory unchanged instead of duplicating items
        // (callers only consume the source stack on `true`).
        let max_stack = 64;
        let capacity = range_capacity(&self.slots, &(HOTBAR_START_SLOT..45), item, max_stack)
            + range_capacity(&self.slots, &(9..HOTBAR_START_SLOT), item, max_stack);
        if capacity < item.count {
            return false;
        }
        let mut remaining = item;
        insert_into_range_partial(
            &mut self.slots,
            HOTBAR_START_SLOT..45,
            &mut remaining,
            max_stack,
        );
        if remaining.count > 0 {
            insert_into_range_partial(
                &mut self.slots,
                9..HOTBAR_START_SLOT,
                &mut remaining,
                max_stack,
            );
        }
        remaining.count == 0
    }

    fn insert_into_player_main_or_hotbar_with_comp(
        &mut self,
        item: SimpleSlot,
        comp: ItemComponentPatch,
    ) -> bool {
        if item.count <= 0 || item.item_id <= 0 {
            return false;
        }
        // See insert_into_player_main_or_hotbar: combined hotbar+main
        // capacity (excluding offhand) is checked before any mutation.
        let max_stack = max_stack_for_comp(&comp);
        let capacity = range_with_comp_capacity(
            &self.slots,
            &self.slot_components,
            &(HOTBAR_START_SLOT..45),
            item,
            &comp,
            max_stack,
        ) + range_with_comp_capacity(
            &self.slots,
            &self.slot_components,
            &(9..HOTBAR_START_SLOT),
            item,
            &comp,
            max_stack,
        );
        if capacity < item.count {
            return false;
        }
        let mut remaining = item;
        insert_into_range_with_comp_partial(
            &mut self.slots,
            &mut self.slot_components,
            HOTBAR_START_SLOT..45,
            &mut remaining,
            &comp,
            max_stack,
        );
        if remaining.count > 0 {
            insert_into_range_with_comp_partial(
                &mut self.slots,
                &mut self.slot_components,
                9..HOTBAR_START_SLOT,
                &mut remaining,
                &comp,
                max_stack,
            );
        }
        remaining.count == 0
    }

    /// Swaps the currently selected hotbar slot with the offhand slot (`45`).
    pub fn swap_offhand(&mut self) {
        let main_idx = HOTBAR_START_SLOT + usize::from(self.selected_hotbar.min(8));
        self.slots.swap(main_idx, 45);
        self.slot_components.swap(main_idx, 45);
        self.state_id = self.state_id.wrapping_add(1);
    }

    /// Inserts `count` of `item_id` into hotbar or main inventory, returning `true` if added.
    pub fn give_item(&mut self, item_id: i32, count: i32) -> bool {
        if item_id <= 0 || count <= 0 {
            return false;
        }
        let ok = self.insert_into_player_main_or_hotbar(SimpleSlot {
            count: count.min(64),
            item_id,
        });
        if ok {
            self.state_id = self.state_id.wrapping_add(1);
        }
        ok
    }

    /// Consumes one item from the currently selected hotbar slot. Returns `false` if empty.
    pub fn consume_held_item(&mut self) -> bool {
        let idx = HOTBAR_START_SLOT + usize::from(self.selected_hotbar.min(8));
        let Some(slot) = self.slots.get_mut(idx) else {
            return false;
        };
        if slot.count <= 0 || slot.item_id <= 0 {
            return false;
        }
        slot.count -= 1;
        if slot.count == 0 {
            slot.item_id = 0;
        }
        self.state_id = self.state_id.wrapping_add(1);
        true
    }

    /// Consumes `amount` of `item_id` across hotbar/main inventory slots (returns `false` if insufficient).
    pub fn consume_item_by_id(&mut self, item_id: i32, amount: i32) -> bool {
        if amount <= 0 {
            return true;
        }
        let total: i32 = self.slots[9..PLAYER_INVENTORY_SLOTS]
            .iter()
            .filter(|s| s.item_id == item_id && s.count > 0)
            .map(|s| s.count)
            .sum();
        if total < amount {
            return false;
        }
        let mut remaining = amount;
        for slot in &mut self.slots[9..PLAYER_INVENTORY_SLOTS] {
            if remaining == 0 {
                break;
            }
            if slot.item_id == item_id && slot.count > 0 {
                let take = remaining.min(slot.count);
                slot.count -= take;
                remaining -= take;
                if slot.count == 0 {
                    slot.item_id = 0;
                }
            }
        }
        self.state_id = self.state_id.wrapping_add(1);
        true
    }

    /// Adds a single block drop item to an existing matching stack or first empty hotbar/main slot.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn give_block_drop(&mut self, block_state: u16) -> bool {
        let Some(item_id) = block_state_to_item_id_with(block_state, &self.registries) else {
            return false;
        };
        for idx in HOTBAR_START_SLOT..PLAYER_INVENTORY_SLOTS {
            if let Some(slot) = self.slots.get_mut(idx)
                && slot.item_id == item_id
                && slot.count > 0
                && slot.count < 64
            {
                slot.count += 1;
                self.state_id = self.state_id.wrapping_add(1);
                return true;
            }
        }
        for idx in 9..PLAYER_INVENTORY_SLOTS {
            if let Some(slot) = self.slots.get_mut(idx)
                && slot.item_id == item_id
                && slot.count > 0
                && slot.count < 64
            {
                slot.count += 1;
                self.state_id = self.state_id.wrapping_add(1);
                return true;
            }
        }
        for idx in (HOTBAR_START_SLOT..PLAYER_INVENTORY_SLOTS).chain(9..HOTBAR_START_SLOT) {
            if let Some(slot) = self.slots.get_mut(idx)
                && slot.count <= 0
            {
                *slot = SimpleSlot { count: 1, item_id };
                self.state_id = self.state_id.wrapping_add(1);
                return true;
            }
        }
        false
    }

    /// Peeks the [`ItemStack`] (including [`ItemComponentPatch`]) that would be dropped
    /// by `Q` (`full_stack == false`) or `Ctrl+Q` (`full_stack == true`) without mutating the inventory.
    #[must_use]
    pub fn peek_drop_selected_hotbar(&self, full_stack: bool) -> Option<ItemStack> {
        let idx = HOTBAR_START_SLOT + usize::from(self.selected_hotbar.min(8));
        let slot = self.slots.get(idx)?;
        if slot.count <= 0 || slot.item_id <= 0 {
            return None;
        }
        let count = if full_stack || slot.count <= 1 {
            slot.count
        } else {
            1
        };
        Some(ItemStack {
            item_id: slot.item_id,
            count,
            components: self.slot_components.get(idx).cloned().unwrap_or_default(),
        })
    }

    /// Inserts as much of `stack` as possible into hotbar (`36..45`) then main inventory (`9..36`),
    /// preserving [`ItemComponentPatch`] and only stacking onto slots with identical components.
    /// Decrements `stack.count` by the amount inserted and returns that amount.
    pub fn insert_item_stack(&mut self, stack: &mut ItemStack) -> i32 {
        if stack.item_id <= 0 || stack.count <= 0 {
            return 0;
        }
        let max_stack = if stack.components.damage.is_some() {
            1
        } else {
            64
        };
        let mut inserted = 0;

        // Pass 1: merge into existing matching stacks (hotbar first, then main inventory)
        for idx in (HOTBAR_START_SLOT..45).chain(9..HOTBAR_START_SLOT) {
            if stack.count <= 0 {
                break;
            }
            let slot = self.slots[idx];
            if slot.item_id == stack.item_id
                && slot.count > 0
                && slot.count < max_stack
                && self.slot_components[idx] == stack.components
            {
                let add = (max_stack - slot.count).min(stack.count);
                self.slots[idx].count += add;
                stack.count -= add;
                inserted += add;
            }
        }

        // Pass 2: place into empty slots (hotbar first, then main inventory)
        for idx in (HOTBAR_START_SLOT..45).chain(9..HOTBAR_START_SLOT) {
            if stack.count <= 0 {
                break;
            }
            if is_empty(self.slots[idx]) {
                let add = stack.count.min(max_stack);
                self.slots[idx] = SimpleSlot {
                    count: add,
                    item_id: stack.item_id,
                };
                self.slot_components[idx] = stack.components.clone();
                stack.count -= add;
                inserted += add;
            }
        }

        if inserted > 0 {
            self.state_id = self.state_id.wrapping_add(1);
        }
        inserted
    }

    /// Drops 1 item (`full_stack == false`, `Q`) or the entire stack (`full_stack == true`, `Ctrl+Q`)
    /// from the selected hotbar slot, returning `true` if the slot changed.
    pub fn drop_selected_hotbar(&mut self, full_stack: bool) -> bool {
        let idx = HOTBAR_START_SLOT + usize::from(self.selected_hotbar.min(8));
        let Some(slot) = self.slots.get_mut(idx) else {
            return false;
        };
        if slot.count <= 0 || slot.item_id <= 0 {
            return false;
        }
        if full_stack || slot.count <= 1 {
            *slot = SimpleSlot::default();
            if let Some(comp) = self.slot_components.get_mut(idx) {
                *comp = ItemComponentPatch::default();
            }
        } else {
            slot.count -= 1;
        }
        self.state_id = self.state_id.wrapping_add(1);
        true
    }

    /// Applies a Creative-mode slot update (`SetCreativeModeSlot`).
    #[allow(dead_code)]
    pub fn set_slot(&mut self, slot_idx: usize, item: SimpleSlot) -> bool {
        let Some(slot) = self.slots.get_mut(slot_idx) else {
            return false;
        };
        *slot = if item.count <= 0 || item.item_id <= 0 {
            SimpleSlot::default()
        } else {
            SimpleSlot {
                count: item.count.min(64),
                item_id: item.item_id,
            }
        };
        self.state_id = self.state_id.wrapping_add(1);
        true
    }

    /// Applies a validated creative inventory update, retaining item components.
    pub fn set_creative_stack(&mut self, slot_idx: usize, item: ItemStack) -> bool {
        if !(1..PLAYER_INVENTORY_SLOTS).contains(&slot_idx)
            || item.count < 0
            || item.count > 64
            || (item.count > 0 && self.registries.item_name_by_id(item.item_id).is_none())
        {
            return false;
        }
        self.slots[slot_idx] = item.to_simple();
        self.slot_components[slot_idx] = if item.count == 0 {
            ItemComponentPatch::default()
        } else {
            item.components
        };
        self.state_id = self.state_id.wrapping_add(1);
        true
    }

    /// Selects an existing block item or creates it in creative mode.
    pub fn pick_block_item(&mut self, item_id: i32, creative: bool) -> Option<u8> {
        self.registries.item_name_by_id(item_id)?;
        if let Some(index) = (0..9).find(|&i| {
            self.slots[HOTBAR_START_SLOT + i].count > 0
                && self.slots[HOTBAR_START_SLOT + i].item_id == item_id
        }) {
            self.selected_hotbar = index as u8;
        } else if let Some(index) = (9..HOTBAR_START_SLOT)
            .find(|&i| self.slots[i].count > 0 && self.slots[i].item_id == item_id)
        {
            let target = HOTBAR_START_SLOT + usize::from(self.selected_hotbar.min(8));
            self.slots.swap(index, target);
            self.slot_components.swap(index, target);
            self.state_id = self.state_id.wrapping_add(1);
        } else if creative {
            let index = (0..9)
                .find(|&i| self.slots[HOTBAR_START_SLOT + i].count <= 0)
                .unwrap_or(usize::from(self.selected_hotbar.min(8)));
            self.selected_hotbar = index as u8;
            self.slots[HOTBAR_START_SLOT + index] = SimpleSlot { count: 1, item_id };
            self.slot_components[HOTBAR_START_SLOT + index] = ItemComponentPatch::default();
            self.state_id = self.state_id.wrapping_add(1);
        } else {
            return None;
        }
        Some(self.selected_hotbar)
    }
}

fn hotbar_swap_target(button: i8) -> Option<usize> {
    match button {
        0..=8 => Some(HOTBAR_START_SLOT + usize::from(button as u8)),
        40 => Some(45),
        _ => None,
    }
}

/// Click mode/button shapes the container engine implements
/// (`0` pickup, `1` quick-move, `2` swap, `4` throw, `6` pickup-all).
/// Quick-craft drags (`5`) and creative clone (`3`) are rejected rather
/// than half-applied.
fn click_shape_valid(mode: i32, button: i8) -> bool {
    match mode {
        0 | 1 | 4 => matches!(button, 0 | 1),
        2 => matches!(button, 0..=8 | 40),
        6 => button == 0,
        _ => false,
    }
}

/// Rejects impossible stacks (negative, oversized, or an item id without
/// a count) before they can reach arithmetic that assumes `0..=64`.
fn stack_is_sane(slot: SimpleSlot) -> bool {
    slot.count >= 0 && slot.count <= 64 && (slot.count == 0 || slot.item_id > 0)
}

fn collect_matching_with_comp(
    carried: &mut SimpleSlot,
    carried_comp: &ItemComponentPatch,
    slots: &mut [SimpleSlot],
    mut slot_comps: Option<&mut [ItemComponentPatch]>,
) -> bool {
    let mut changed = false;
    for (idx, slot) in slots.iter_mut().enumerate() {
        if carried.count >= 64 {
            break;
        }
        let same_comp = slot_comps
            .as_deref()
            .and_then(|sc| sc.get(idx))
            .is_none_or(|c| c == carried_comp);
        if !is_empty(*slot) && slot.item_id == carried.item_id && same_comp {
            let take = (64 - carried.count).min(slot.count);
            carried.count += take;
            slot.count -= take;
            if slot.count <= 0 {
                *slot = SimpleSlot::default();
                if let Some(sc) = slot_comps.as_deref_mut()
                    && let Some(c) = sc.get_mut(idx)
                {
                    *c = ItemComponentPatch::default();
                }
            }
            changed = true;
        }
    }
    changed
}

/// Returns `(food, saturation)` restored when consuming `item_id` using `items`, or `None` if not edible.
#[must_use]
pub const fn food_nutrition_with(item_id: i32, items: &ItemIds) -> Option<(i32, f32)> {
    if item_id == items.apple {
        Some((4, 2.4))
    } else if item_id == items.bread {
        Some((5, 6.0))
    } else if item_id == items.cooked_porkchop {
        Some((8, 12.8))
    } else {
        None
    }
}

/// Returns vanilla max durability for damageable tools/weapons, or `None` for non-tools.
#[must_use]
pub fn tool_max_durability(item_name: &str) -> Option<i32> {
    if item_name.starts_with("minecraft:wooden_") {
        return Some(59);
    }
    if item_name.starts_with("minecraft:stone_") {
        return Some(131);
    }
    if item_name.starts_with("minecraft:iron_") {
        return Some(250);
    }
    if item_name.starts_with("minecraft:golden_") {
        return Some(32);
    }
    if item_name.starts_with("minecraft:diamond_") {
        return Some(1561);
    }
    if item_name.starts_with("minecraft:netherite_") {
        return Some(2031);
    }
    match item_name {
        "minecraft:shears" => Some(238),
        "minecraft:bow" => Some(384),
        "minecraft:flint_and_steel" => Some(64),
        "minecraft:shield" => Some(336),
        _ => None,
    }
}

/// Returns melee attack damage for the held `item_id` using `items`.
#[must_use]
pub const fn tool_attack_damage_with(item_id: i32, items: &ItemIds) -> f32 {
    if item_id == items.wooden_pickaxe {
        7.0
    } else if item_id == items.stick {
        5.5
    } else {
        5.0
    }
}

/// Maps a held item ID to a placeable block state ID using `regs` (`None` if not a block).
#[must_use]
pub fn item_id_to_block_state_with(item_id: i32, regs: &Version26_3Registries) -> Option<u16> {
    let name = regs.item_name_by_id(item_id)?;
    let block_name = match name {
        "minecraft:air" | "minecraft:water_bucket" | "minecraft:lava_bucket" => return None,
        "minecraft:redstone" => "minecraft:redstone_wire",
        "minecraft:wheat_seeds" => "minecraft:wheat",
        "minecraft:carrot" => "minecraft:carrots",
        "minecraft:potato" => "minecraft:potatoes",
        "minecraft:beetroot_seeds" => "minecraft:beetroots",
        "minecraft:melon_seeds" => "minecraft:melon_stem",
        "minecraft:pumpkin_seeds" => "minecraft:pumpkin_stem",
        "minecraft:sweet_berries" => "minecraft:sweet_berry_bush",
        "minecraft:string" => "minecraft:tripwire",
        "minecraft:cocoa_beans" => "minecraft:cocoa",
        "minecraft:kelp" => "minecraft:kelp_plant",
        other => other,
    };
    regs.block_by_name(block_name).map(|b| b.default_state)
}

/// Maps a broken block state ID to its Survival item drop using `regs` (`None` if unbreakable/no drop).
#[must_use]
pub fn block_state_to_item_id_with(block_state: u16, regs: &Version26_3Registries) -> Option<i32> {
    if regs.is_air_state(block_state) || regs.is_fluid_state(block_state) {
        return None;
    }
    let def = regs.block_by_state(block_state)?;
    let drop_name = match def.name.as_str() {
        "minecraft:bedrock"
        | "minecraft:fire"
        | "minecraft:soul_fire"
        | "minecraft:nether_portal"
        | "minecraft:end_portal"
        | "minecraft:barrier"
        | "minecraft:command_block"
        | "minecraft:chain_command_block"
        | "minecraft:repeating_command_block"
        | "minecraft:structure_block"
        | "minecraft:jigsaw"
        | "minecraft:light"
        | "minecraft:glass"
        | "minecraft:glass_pane"
        | "minecraft:tinted_glass"
        | "minecraft:ice"
        | "minecraft:packed_ice"
        | "minecraft:blue_ice"
        | "minecraft:spawner"
        | "minecraft:piston_head"
        | "minecraft:moving_piston"
        | "minecraft:tall_grass"
        | "minecraft:short_grass"
        | "minecraft:fern"
        | "minecraft:large_fern"
        | "minecraft:dead_bush"
        | "minecraft:cobweb"
        | "minecraft:infested_stone"
        | "minecraft:infested_cobblestone"
        | "minecraft:infested_stone_bricks"
        | "minecraft:infested_mossy_stone_bricks"
        | "minecraft:infested_cracked_stone_bricks"
        | "minecraft:infested_chiseled_stone_bricks"
        | "minecraft:infested_deepslate" => return None,
        "minecraft:stone" => "minecraft:cobblestone",
        "minecraft:deepslate" => "minecraft:cobbled_deepslate",
        "minecraft:grass_block"
        | "minecraft:podzol"
        | "minecraft:mycelium"
        | "minecraft:farmland"
        | "minecraft:dirt_path" => "minecraft:dirt",
        "minecraft:redstone_wire" => "minecraft:redstone",
        "minecraft:wall_torch" => "minecraft:torch",
        "minecraft:redstone_wall_torch" => "minecraft:redstone_torch",
        "minecraft:soul_wall_torch" => "minecraft:soul_torch",
        "minecraft:copper_wall_torch" => "minecraft:copper_torch",
        "minecraft:bamboo_sapling" => "minecraft:bamboo",
        "minecraft:cocoa" => "minecraft:cocoa_beans",
        "minecraft:sweet_berry_bush" => "minecraft:sweet_berries",
        "minecraft:carrots" => "minecraft:carrot",
        "minecraft:potatoes" => "minecraft:potato",
        "minecraft:beetroots" => "minecraft:beetroot",
        "minecraft:coal_ore" | "minecraft:deepslate_coal_ore" => "minecraft:coal",
        "minecraft:iron_ore" | "minecraft:deepslate_iron_ore" => "minecraft:raw_iron",
        "minecraft:copper_ore" | "minecraft:deepslate_copper_ore" => "minecraft:raw_copper",
        "minecraft:gold_ore" | "minecraft:deepslate_gold_ore" => "minecraft:raw_gold",
        "minecraft:redstone_ore" | "minecraft:deepslate_redstone_ore" => "minecraft:redstone",
        "minecraft:lapis_ore" | "minecraft:deepslate_lapis_ore" => "minecraft:lapis_lazuli",
        "minecraft:emerald_ore" | "minecraft:deepslate_emerald_ore" => "minecraft:emerald",
        "minecraft:diamond_ore" | "minecraft:deepslate_diamond_ore" => "minecraft:diamond",
        "minecraft:nether_quartz_ore" => "minecraft:quartz",
        "minecraft:nether_gold_ore" => "minecraft:gold_nugget",
        "minecraft:clay" => "minecraft:clay_ball",
        "minecraft:glowstone" => "minecraft:glowstone_dust",
        "minecraft:sea_lantern" => "minecraft:prismarine_crystals",
        "minecraft:bookshelf" => "minecraft:book",
        "minecraft:melon" => "minecraft:melon_slice",
        "minecraft:snow" | "minecraft:snow_block" => "minecraft:snowball",
        other => other,
    };
    regs.item_by_name(drop_name)
}

const fn is_empty(slot: SimpleSlot) -> bool {
    slot.count <= 0 || slot.item_id <= 0
}

pub(crate) fn apply_pickup_or_place(target: &mut SimpleSlot, carried: &mut SimpleSlot, button: i8) {
    let mut t_comp = ItemComponentPatch::default();
    let mut c_comp = ItemComponentPatch::default();
    apply_pickup_or_place_with_comp(target, &mut t_comp, carried, &mut c_comp, button);
}

fn apply_pickup_or_place_with_comp(
    target: &mut SimpleSlot,
    target_comp: &mut ItemComponentPatch,
    carried: &mut SimpleSlot,
    carried_comp: &mut ItemComponentPatch,
    button: i8,
) {
    if is_empty(*carried) {
        if is_empty(*target) {
            return;
        }
        if button == 1 && target.count > 1 {
            let take = (target.count + 1) / 2;
            *carried = SimpleSlot {
                count: take,
                item_id: target.item_id,
            };
            *carried_comp = target_comp.clone();
            target.count -= take;
        } else {
            *carried = *target;
            *carried_comp = std::mem::take(target_comp);
            *target = SimpleSlot::default();
        }
        return;
    }

    if is_empty(*target) {
        if button == 1 {
            *target = SimpleSlot {
                count: 1,
                item_id: carried.item_id,
            };
            *target_comp = carried_comp.clone();
            carried.count -= 1;
            if carried.count <= 0 {
                *carried = SimpleSlot::default();
                *carried_comp = ItemComponentPatch::default();
            }
        } else {
            *target = *carried;
            *target_comp = std::mem::take(carried_comp);
            *carried = SimpleSlot::default();
        }
        return;
    }

    if target.item_id == carried.item_id && *target_comp == *carried_comp {
        let space = 64 - target.count;
        if space > 0 {
            let move_n = if button == 1 {
                1
            } else {
                carried.count.min(space)
            };
            target.count += move_n;
            carried.count -= move_n;
            if carried.count <= 0 {
                *carried = SimpleSlot::default();
                *carried_comp = ItemComponentPatch::default();
            }
        }
    } else if button == 0 {
        std::mem::swap(target, carried);
        std::mem::swap(target_comp, carried_comp);
    }
}

/// Stack limit used by the `insert_into_*` helpers, mirroring
/// [`PlayerInventory::insert_item_stack`]: damaged items do not stack.
fn max_stack_for_comp(comp: &ItemComponentPatch) -> i32 {
    if comp.damage.is_some() { 1 } else { 64 }
}

/// Total number of `item` that fits in `range`: headroom in matching
/// partial stacks plus `max_stack` per empty slot. Computed without
/// mutating anything, so callers can reject an insert up front instead
/// of partially filling stacks and then failing (which duplicated
/// items, since callers only consume the source on success).
fn range_capacity(
    slots: &[SimpleSlot],
    range: &std::ops::Range<usize>,
    item: SimpleSlot,
    max_stack: i32,
) -> i32 {
    let mut capacity = 0;
    for idx in range.clone() {
        if let Some(slot) = slots.get(idx) {
            if is_empty(*slot) {
                capacity += max_stack;
            } else if slot.item_id == item.item_id && slot.count < max_stack {
                capacity += max_stack - slot.count;
            }
        }
    }
    capacity
}

fn range_with_comp_capacity(
    slots: &[SimpleSlot],
    slot_comps: &[ItemComponentPatch],
    range: &std::ops::Range<usize>,
    item: SimpleSlot,
    comp: &ItemComponentPatch,
    max_stack: i32,
) -> i32 {
    let mut capacity = 0;
    for idx in range.clone() {
        if let Some(slot) = slots.get(idx) {
            if is_empty(*slot) {
                capacity += max_stack;
            } else if slot.item_id == item.item_id
                && slot_comps.get(idx).is_none_or(|c| c == comp)
                && slot.count < max_stack
            {
                capacity += max_stack - slot.count;
            }
        }
    }
    capacity
}

fn slice_with_comp_capacity(
    slice: &[SimpleSlot],
    slice_comps: Option<&Vec<ItemComponentPatch>>,
    item: SimpleSlot,
    comp: &ItemComponentPatch,
    max_stack: i32,
) -> i32 {
    let mut capacity = 0;
    for (idx, slot) in slice.iter().enumerate() {
        if is_empty(*slot) {
            capacity += max_stack;
        } else {
            let same_comp = slice_comps
                .and_then(|sc| sc.get(idx))
                .is_none_or(|c| c == comp);
            if slot.item_id == item.item_id && same_comp && slot.count < max_stack {
                capacity += max_stack - slot.count;
            }
        }
    }
    capacity
}

/// Inserts as much of `item` as fits in `range` (topping up matching
/// partial stacks first, then filling empty slots up to `max_stack`
/// each), leaving the uninserted remainder in `item`. Callers that need
/// all-or-nothing semantics must check [`range_capacity`] first.
fn insert_into_range_partial(
    slots: &mut [SimpleSlot],
    range: std::ops::Range<usize>,
    item: &mut SimpleSlot,
    max_stack: i32,
) {
    for idx in range.clone() {
        if item.count <= 0 {
            return;
        }
        if let Some(slot) = slots.get_mut(idx)
            && !is_empty(*slot)
            && slot.item_id == item.item_id
            && slot.count < max_stack
        {
            let add = item.count.min(max_stack - slot.count);
            slot.count += add;
            item.count -= add;
        }
    }
    for idx in range {
        if item.count <= 0 {
            return;
        }
        if let Some(slot) = slots.get_mut(idx)
            && is_empty(*slot)
        {
            let add = item.count.min(max_stack);
            *slot = SimpleSlot {
                count: add,
                item_id: item.item_id,
            };
            item.count -= add;
        }
    }
}

fn insert_into_range_with_comp_partial(
    slots: &mut [SimpleSlot],
    slot_comps: &mut [ItemComponentPatch],
    range: std::ops::Range<usize>,
    item: &mut SimpleSlot,
    comp: &ItemComponentPatch,
    max_stack: i32,
) {
    for idx in range.clone() {
        if item.count <= 0 {
            return;
        }
        if let Some(slot) = slots.get_mut(idx)
            && !is_empty(*slot)
            && slot.item_id == item.item_id
            && slot_comps.get(idx).is_none_or(|c| c == comp)
            && slot.count < max_stack
        {
            let add = item.count.min(max_stack - slot.count);
            slot.count += add;
            item.count -= add;
        }
    }
    for idx in range {
        if item.count <= 0 {
            return;
        }
        if let Some(slot) = slots.get_mut(idx)
            && is_empty(*slot)
        {
            let add = item.count.min(max_stack);
            *slot = SimpleSlot {
                count: add,
                item_id: item.item_id,
            };
            if let Some(c) = slot_comps.get_mut(idx) {
                *c = comp.clone();
            }
            item.count -= add;
        }
    }
}

fn insert_into_slice_with_comp(
    slice: &mut [SimpleSlot],
    mut slice_comps: Option<&mut Vec<ItemComponentPatch>>,
    mut item: SimpleSlot,
    comp: ItemComponentPatch,
) -> bool {
    if item.count <= 0 || item.item_id <= 0 {
        return false;
    }
    let max_stack = max_stack_for_comp(&comp);
    if slice_with_comp_capacity(slice, slice_comps.as_deref(), item, &comp, max_stack) < item.count
    {
        return false;
    }
    for (idx, slot) in slice.iter_mut().enumerate() {
        let same_comp = slice_comps
            .as_deref()
            .and_then(|sc| sc.get(idx))
            .is_none_or(|c| *c == comp);
        if !is_empty(*slot) && slot.item_id == item.item_id && same_comp && slot.count < max_stack {
            let add = item.count.min(max_stack - slot.count);
            slot.count += add;
            item.count -= add;
            if item.count == 0 {
                return true;
            }
        }
    }
    for (idx, slot) in slice.iter_mut().enumerate() {
        if item.count == 0 {
            break;
        }
        if is_empty(*slot) {
            let add = item.count.min(max_stack);
            *slot = SimpleSlot {
                count: add,
                item_id: item.item_id,
            };
            if let Some(sc) = slice_comps.as_deref_mut()
                && let Some(c) = sc.get_mut(idx)
            {
                *c = comp.clone();
            }
            item.count -= add;
        }
    }
    item.count == 0
}

fn insert_into_range_with_comp(
    slots: &mut [SimpleSlot],
    slot_comps: &mut [ItemComponentPatch],
    range: std::ops::Range<usize>,
    item: SimpleSlot,
    comp: ItemComponentPatch,
) -> bool {
    if item.count <= 0 || item.item_id <= 0 {
        return false;
    }
    let max_stack = max_stack_for_comp(&comp);
    if range_with_comp_capacity(slots, slot_comps, &range, item, &comp, max_stack) < item.count {
        return false;
    }
    let mut remaining = item;
    insert_into_range_with_comp_partial(slots, slot_comps, range, &mut remaining, &comp, max_stack);
    remaining.count == 0
}

fn insert_into_range(
    slots: &mut [SimpleSlot],
    range: std::ops::Range<usize>,
    item: SimpleSlot,
) -> bool {
    if item.count <= 0 || item.item_id <= 0 {
        return false;
    }
    let max_stack = 64;
    if range_capacity(slots, &range, item, max_stack) < item.count {
        return false;
    }
    let mut remaining = item;
    insert_into_range_partial(slots, range, &mut remaining, max_stack);
    remaining.count == 0
}

#[cfg(test)]
mod crafting_tests {
    use super::*;

    /// Synthetic provider plus the few items the synthetic fixture lacks.
    struct ExtraItemsProvider(crate::registries::Synthetic26_3TestProvider);

    const EXTRA_ITEMS: &[(&str, i32)] = &[
        ("minecraft:shulker_box", 9001),
        ("minecraft:diamond_pickaxe", 9002),
        ("minecraft:netherite_ingot", 9003),
        ("minecraft:netherite_upgrade_smithing_template", 9004),
        ("minecraft:netherite_pickaxe", 9005),
        ("minecraft:stone_slab", 9006),
        ("minecraft:stone", 9007),
    ];

    impl rad_core::registry_provider::RegistryProvider for ExtraItemsProvider {
        fn metadata(&self) -> rad_core::registry_provider::VersionMetadata {
            self.0.metadata()
        }
        fn block_by_name(
            &self,
            name: &str,
        ) -> Option<rad_core::registry_provider::BlockRegistryEntry> {
            self.0.block_by_name(name)
        }
        fn block_by_state(
            &self,
            state: u16,
        ) -> Option<rad_core::registry_provider::BlockRegistryEntry> {
            self.0.block_by_state(state)
        }
        fn item_by_name(&self, name: &str) -> Option<i32> {
            EXTRA_ITEMS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, id)| *id)
                .or_else(|| self.0.item_by_name(name))
        }
        fn item_name_by_id(&self, id: i32) -> Option<&str> {
            EXTRA_ITEMS
                .iter()
                .find(|(_, i)| *i == id)
                .map(|(n, _)| *n)
                .or_else(|| self.0.item_name_by_id(id))
        }
        fn entity_by_name(&self, name: &str) -> Option<i32> {
            self.0.entity_by_name(name)
        }
        fn menu_by_name(&self, name: &str) -> Option<i32> {
            self.0.menu_by_name(name)
        }
        fn block_tags(
            &self,
        ) -> Result<
            Vec<rad_core::registry_provider::TagDefinition>,
            rad_core::registry_provider::RegistryProviderError,
        > {
            self.0.block_tags()
        }
        fn item_tags(
            &self,
        ) -> Result<
            Vec<rad_core::registry_provider::TagDefinition>,
            rad_core::registry_provider::RegistryProviderError,
        > {
            self.0.item_tags()
        }
        fn core_registry_tags(
            &self,
        ) -> Result<
            Vec<rad_core::registry_provider::RegistryTagSet>,
            rad_core::registry_provider::RegistryProviderError,
        > {
            self.0.core_registry_tags()
        }
    }

    fn extra_registries() -> Arc<Version26_3Registries> {
        Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(ExtraItemsProvider(
                    crate::registries::synthetic_26_3_test_provider(),
                )),
                true,
            )
            .unwrap(),
        )
    }

    #[test]
    fn craft3x3_supports_shifted_2x2_and_tools() {
        let registries = Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        let items = &registries.items;

        // Shifted 2x2 crafting_table in bottom-right of 3x3 grid (indices 5,6,8,9)
        inv.craft3x3 = [SimpleSlot::default(); 10];
        for idx in [5, 6, 8, 9] {
            inv.craft3x3[idx] = SimpleSlot {
                count: 1,
                item_id: items.oak_planks,
            };
        }
        inv.update_craft3x3_result();
        assert_eq!(
            inv.craft3x3[0],
            SimpleSlot {
                count: 1,
                item_id: items.crafting_table,
            }
        );

        // Shifted stick in center-bottom (indices 5, 8)
        inv.craft3x3 = [SimpleSlot::default(); 10];
        inv.craft3x3[5] = SimpleSlot {
            count: 1,
            item_id: items.oak_planks,
        };
        inv.craft3x3[8] = SimpleSlot {
            count: 1,
            item_id: items.oak_planks,
        };
        inv.update_craft3x3_result();
        assert_eq!(
            inv.craft3x3[0],
            SimpleSlot {
                count: 4,
                item_id: items.stick,
            }
        );

        // Shifted torch in right column (indices 3, 6)
        inv.craft3x3 = [SimpleSlot::default(); 10];
        inv.craft3x3[3] = SimpleSlot {
            count: 1,
            item_id: items.coal,
        };
        inv.craft3x3[6] = SimpleSlot {
            count: 1,
            item_id: items.stick,
        };
        inv.update_craft3x3_result();
        assert_eq!(
            inv.craft3x3[0],
            SimpleSlot {
                count: 4,
                item_id: items.torch,
            }
        );

        // Wooden pickaxe
        inv.craft3x3 = [SimpleSlot::default(); 10];
        for idx in [1, 2, 3] {
            inv.craft3x3[idx] = SimpleSlot {
                count: 1,
                item_id: items.oak_planks,
            };
        }
        inv.craft3x3[5] = SimpleSlot {
            count: 1,
            item_id: items.stick,
        };
        inv.craft3x3[8] = SimpleSlot {
            count: 1,
            item_id: items.stick,
        };
        inv.update_craft3x3_result();
        assert_eq!(
            inv.craft3x3[0],
            SimpleSlot {
                count: 1,
                item_id: items.wooden_pickaxe,
            }
        );
    }

    #[test]
    fn bed_door_trapdoor_fence_gate_pressure_plate_and_redstone_torch_craft() {
        let registries = Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        let p = registries.items.oak_planks;
        let stick = registries.items.stick;

        if let Some(oak_door) = registries.item_by_name("minecraft:oak_door") {
            inv.craft3x3 = [SimpleSlot::default(); 10];
            for idx in [1, 2, 4, 5, 7, 8] {
                inv.craft3x3[idx] = SimpleSlot {
                    count: 1,
                    item_id: p,
                };
            }
            inv.update_craft3x3_result();
            assert_eq!(
                inv.craft3x3[0],
                SimpleSlot {
                    count: 3,
                    item_id: oak_door
                }
            );
        }

        if let Some(oak_trapdoor) = registries.item_by_name("minecraft:oak_trapdoor") {
            inv.craft3x3 = [SimpleSlot::default(); 10];
            for idx in [1, 2, 3, 4, 5, 6] {
                inv.craft3x3[idx] = SimpleSlot {
                    count: 1,
                    item_id: p,
                };
            }
            inv.update_craft3x3_result();
            assert_eq!(
                inv.craft3x3[0],
                SimpleSlot {
                    count: 2,
                    item_id: oak_trapdoor
                }
            );
        }

        if let Some(oak_gate) = registries.item_by_name("minecraft:oak_fence_gate") {
            inv.craft3x3 = [SimpleSlot::default(); 10];
            for idx in [1, 3, 4, 6] {
                inv.craft3x3[idx] = SimpleSlot {
                    count: 1,
                    item_id: stick,
                };
            }
            for idx in [2, 5] {
                inv.craft3x3[idx] = SimpleSlot {
                    count: 1,
                    item_id: p,
                };
            }
            inv.update_craft3x3_result();
            assert_eq!(
                inv.craft3x3[0],
                SimpleSlot {
                    count: 1,
                    item_id: oak_gate
                }
            );
        }
    }

    #[test]
    fn wood_to_planks_sticks_and_wooden_pickaxe_progression() {
        let registries = Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        let items = &registries.items;

        // 1. Oak log -> 4 oak planks in 2x2 player craft grid (slots 1..=4, result at 0)
        inv.slots[1] = SimpleSlot {
            count: 1,
            item_id: items.oak_log,
        };
        inv.update_craft_result();
        assert_eq!(
            inv.slots[0],
            SimpleSlot {
                count: 4,
                item_id: items.oak_planks,
            }
        );

        // 2. If stone_pickaxe & iron_pickaxe are present in registries, verify stone and iron tool recipes too
        if let (Some(cobble), Some(stone_pick), Some(iron), Some(iron_pick)) = (
            registries.item_by_name("minecraft:cobblestone"),
            registries.item_by_name("minecraft:stone_pickaxe"),
            registries.item_by_name("minecraft:iron_ingot"),
            registries.item_by_name("minecraft:iron_pickaxe"),
        ) {
            for (mat, expected) in [(cobble, stone_pick), (iron, iron_pick)] {
                inv.craft3x3 = [SimpleSlot::default(); 10];
                for top in [1, 2, 3] {
                    inv.craft3x3[top] = SimpleSlot {
                        count: 1,
                        item_id: mat,
                    };
                }
                inv.craft3x3[5] = SimpleSlot {
                    count: 1,
                    item_id: items.stick,
                };
                inv.craft3x3[8] = SimpleSlot {
                    count: 1,
                    item_id: items.stick,
                };
                inv.update_craft3x3_result();
                assert_eq!(
                    inv.craft3x3[0],
                    SimpleSlot {
                        count: 1,
                        item_id: expected,
                    }
                );
            }
        }
    }

    #[test]
    fn held_tool_durability_damages_respects_unbreakable_and_breaks() {
        let registries = Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        inv.set_selected_hotbar(0);
        inv.slots[36] = SimpleSlot {
            count: 1,
            item_id: registries.items.wooden_pickaxe,
        };
        inv.slot_components[36] = ItemComponentPatch::default();

        // 58 hits leave tool alive with damage=58
        for _ in 0..58 {
            let res = inv
                .damage_held_tool(1)
                .expect("wooden_pickaxe should take damage");
            assert_eq!(res.2.count, 1);
        }
        assert_eq!(inv.slot_components[36].damage, Some(58));

        // 59th hit breaks wooden_pickaxe (59 max durability)
        let broken = inv.damage_held_tool(1).expect("59th hit breaks tool");
        assert_eq!(broken.2.count, 0);
        assert_eq!(inv.slots[36].count, 0);

        // Unbreakable tool never takes damage
        inv.slots[36] = SimpleSlot {
            count: 1,
            item_id: registries.items.wooden_pickaxe,
        };
        inv.slot_components[36] = ItemComponentPatch {
            unbreakable: true,
            ..Default::default()
        };
        assert!(inv.damage_held_tool(1).is_none());

        // Anvil craft across inventory slots renames and consumes XP
        let mut xp = crate::gameplay::xp::PlayerXpState::default();
        xp.add_levels(3);
        inv.slots[37] = SimpleSlot::default();
        let cost = inv
            .anvil_craft_slots(36, 37, 38, Some("Starter Pick"), &mut xp, false)
            .unwrap();
        assert_eq!(cost, 1);
        assert_eq!(xp.level, 2);
        assert_eq!(
            inv.slot_components[38].custom_name.as_deref(),
            Some("Starter Pick")
        );
        assert_eq!(inv.slots[36].count, 0);
        assert_eq!(inv.slots[38].count, 1);

        // Stonecutter craft on PlayerInventory slots
        if let Some(cobble_id) = registries.item_by_name("minecraft:cobblestone") {
            inv.slots[39] = SimpleSlot {
                count: 2,
                item_id: cobble_id,
            };
            if let Some(slab) = inv.stonecutter_craft_slots(39, 40, "minecraft:cobblestone_slab") {
                assert_eq!(slab.count, 2);
                assert_eq!(inv.slots[39].count, 1);
            }
        }

        // Smithing Table upgrade on PlayerInventory slots (when Netherite items exist in registry)
        if let (Some(tmpl), Some(base), Some(add), Some(expected)) = (
            registries.item_by_name("minecraft:netherite_upgrade_smithing_template"),
            registries.item_by_name("minecraft:diamond_pickaxe"),
            registries.item_by_name("minecraft:netherite_ingot"),
            registries.item_by_name("minecraft:netherite_pickaxe"),
        ) {
            inv.slots[41] = SimpleSlot {
                count: 1,
                item_id: tmpl,
            };
            inv.slots[42] = SimpleSlot {
                count: 1,
                item_id: base,
            };
            inv.slots[43] = SimpleSlot {
                count: 1,
                item_id: add,
            };
            let upgraded = inv.smithing_upgrade_slots(41, 42, 43, 44).unwrap();
            assert_eq!(upgraded.item_id, expected);
            assert_eq!(inv.slots[41].count, 0);
            assert_eq!(inv.slots[42].count, 0);
            assert_eq!(inv.slots[43].count, 0);
        }
    }

    #[test]
    fn insert_into_full_partial_inventory_fails_without_mutating() {
        let registries = Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let item_id = registries.items.oak_planks;
        let slot = |count: i32| SimpleSlot { count, item_id };

        // Player inventory with only partial stacks (63) in hotbar+main and
        // no empty slot there (offhand left empty on purpose: it must not
        // be used). A full-stack insert must fail and change nothing, so
        // callers that keep the source stack cannot duplicate items.
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        for s in &mut inv.slots {
            *s = SimpleSlot::default();
        }
        for c in &mut inv.slot_components {
            *c = ItemComponentPatch::default();
        }
        for s in &mut inv.slots[9..45] {
            *s = slot(63);
        }
        let before_slots = inv.slots.clone();
        let before_comps = inv.slot_components.clone();
        assert!(!inv.insert_into_player_main_or_hotbar(slot(64)));
        assert_eq!(inv.slots, before_slots);
        assert_eq!(inv.slot_components, before_comps);
        assert!(
            !inv.insert_into_player_main_or_hotbar_with_comp(
                slot(64),
                ItemComponentPatch::default()
            )
        );
        assert_eq!(inv.slots, before_slots);
        assert_eq!(inv.slot_components, before_comps);
        assert!(is_empty(inv.slots[45]));

        // Success cases still insert the full amount.
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        for s in &mut inv.slots {
            *s = SimpleSlot::default();
        }
        inv.slots[HOTBAR_START_SLOT] = slot(63);
        assert!(inv.insert_into_player_main_or_hotbar(slot(64)));
        assert_eq!(inv.slots[HOTBAR_START_SLOT], slot(64));
        assert_eq!(inv.slots[HOTBAR_START_SLOT + 1], slot(63));

        // Split across hotbar and main when neither alone fits the stack.
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        for s in &mut inv.slots {
            *s = SimpleSlot::default();
        }
        let other = registries.item_by_name("minecraft:stone").unwrap_or(1);
        for s in &mut inv.slots[9..45] {
            *s = SimpleSlot {
                count: 64,
                item_id: other,
            };
        }
        inv.slots[HOTBAR_START_SLOT] = slot(63);
        inv.slots[9] = slot(63);
        assert!(inv.insert_into_player_main_or_hotbar(slot(2)));
        assert_eq!(inv.slots[HOTBAR_START_SLOT], slot(64));
        assert_eq!(inv.slots[9], slot(64));
        assert!(is_empty(inv.slots[45]));

        // Range helpers: insufficient total headroom fails unchanged,
        // exactly fitting headroom succeeds.
        let mut slots = vec![slot(63), slot(63), slot(63)];
        let before = slots.clone();
        assert!(!insert_into_range(&mut slots, 0..3, slot(4)));
        assert_eq!(slots, before);
        assert!(insert_into_range(&mut slots, 0..3, slot(3)));
        assert_eq!(slots, vec![slot(64), slot(64), slot(64)]);

        let mut slots = vec![slot(63), slot(63)];
        let mut comps = vec![ItemComponentPatch::default(); 2];
        let before = slots.clone();
        assert!(!insert_into_range_with_comp(
            &mut slots,
            &mut comps,
            0..2,
            slot(3),
            ItemComponentPatch::default()
        ));
        assert_eq!(slots, before);
        assert!(insert_into_range_with_comp(
            &mut slots,
            &mut comps,
            0..2,
            slot(2),
            ItemComponentPatch::default()
        ));
        assert_eq!(slots, vec![slot(64), slot(64)]);

        let mut chest = vec![slot(63), slot(63)];
        let mut chest_comps = vec![ItemComponentPatch::default(); 2];
        let before = chest.clone();
        assert!(!insert_into_slice_with_comp(
            &mut chest,
            Some(&mut chest_comps),
            slot(3),
            ItemComponentPatch::default()
        ));
        assert_eq!(chest, before);
        assert!(insert_into_slice_with_comp(
            &mut chest,
            Some(&mut chest_comps),
            slot(2),
            ItemComponentPatch::default()
        ));
        assert_eq!(chest, vec![slot(64), slot(64)]);

        // Damaged items stack to 1 (mirroring insert_item_stack): one
        // empty slot fits one damaged item, not two.
        let damaged = ItemComponentPatch {
            damage: Some(1),
            ..ItemComponentPatch::default()
        };
        let mut slots = vec![SimpleSlot::default()];
        let mut comps = vec![ItemComponentPatch::default()];
        assert!(!insert_into_range_with_comp(
            &mut slots,
            &mut comps,
            0..1,
            slot(2),
            damaged.clone()
        ));
        assert_eq!(slots, vec![SimpleSlot::default()]);
        assert!(insert_into_range_with_comp(
            &mut slots,
            &mut comps,
            0..1,
            slot(1),
            damaged.clone()
        ));
        assert_eq!(slots, vec![slot(1)]);
        assert_eq!(comps[0], damaged);
    }

    #[test]
    fn registry_craft_smelt_stonecutter_smithing_anvil_grindstone_end_to_end() {
        let registries = extra_registries();
        let id = |n: &str| registries.item_by_name(n).unwrap();
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        assert!(!inv.recipes.is_empty());
        assert!(inv.recipes.counts_by_kind()["crafting_shaped"] > 0);
        assert!(inv.recipes.counts_by_kind()["smelting"] > 0);

        // Oak log -> 4 oak planks through the 2x2 menu handler.
        inv.slots[1] = SimpleSlot {
            count: 1,
            item_id: id("minecraft:oak_log"),
        };
        inv.update_craft_result();
        assert_eq!(
            inv.slots[0],
            SimpleSlot {
                count: 4,
                item_id: id("minecraft:oak_planks")
            }
        );

        // Iron smelting through the registry, agreeing with FurnaceEntity.
        let (out, xp) = inv
            .cooking_result(
                registry::CookingMethod::Smelting,
                SimpleSlot {
                    count: 1,
                    item_id: id("minecraft:raw_iron"),
                },
            )
            .unwrap();
        assert_eq!(out.item_id, id("minecraft:iron_ingot"));
        assert!(xp > 0.0);
        assert_eq!(
            crate::world::sim::FurnaceEntity::smelt_result_with(
                id("minecraft:raw_iron"),
                registries.provider().as_ref(),
            ),
            Some(out.item_id)
        );

        // Stonecutter conversion; stale state id rejected without mutation.
        inv.slots[20] = SimpleSlot {
            count: 2,
            item_id: id("minecraft:stone"),
        };
        let before = inv.slots.clone();
        assert!(
            inv.stonecutter_craft_slots_checked(inv.state_id + 99, 20, 21, "minecraft:stone_slab")
                .is_err()
        );
        assert_eq!(inv.slots, before);
        let out = inv
            .stonecutter_craft_slots_checked(inv.state_id, 20, 21, "minecraft:stone_slab")
            .unwrap()
            .unwrap();
        assert_eq!(
            out,
            SimpleSlot {
                count: 2,
                item_id: id("minecraft:stone_slab")
            }
        );
        assert_eq!(inv.slots[20].count, 1);

        // Smithing upgrade consumes template + addition, clears base.
        inv.slots[22] = SimpleSlot {
            count: 1,
            item_id: id("minecraft:netherite_upgrade_smithing_template"),
        };
        inv.slots[23] = SimpleSlot {
            count: 1,
            item_id: id("minecraft:diamond_pickaxe"),
        };
        inv.slots[24] = SimpleSlot {
            count: 1,
            item_id: id("minecraft:netherite_ingot"),
        };
        let upgraded = inv.smithing_upgrade_slots(22, 23, 24, 25).unwrap();
        assert_eq!(upgraded.item_id, id("minecraft:netherite_pickaxe"));
        assert_eq!(inv.slots[22].count, 0);
        assert_eq!(inv.slots[23].count, 0);
        assert_eq!(inv.slots[24].count, 0);

        // Anvil material repair: damaged wooden pickaxe + 3 oak planks.
        let mut xp = crate::gameplay::xp::PlayerXpState::default();
        xp.add_levels(5);
        inv.slots[26] = SimpleSlot {
            count: 1,
            item_id: id("minecraft:wooden_pickaxe"),
        };
        inv.slot_components[26] = ItemComponentPatch {
            damage: Some(40),
            max_damage: Some(59),
            ..Default::default()
        };
        inv.slots[27] = SimpleSlot {
            count: 3,
            item_id: id("minecraft:oak_planks"),
        };
        let before27 = inv.slots[27];
        assert!(matches!(
            inv.anvil_craft_slots_checked(Some(inv.state_id + 7), 26, 27, 28, None, &mut xp, false),
            Err(anvil::AnvilError::InvalidInputs)
        ));
        assert_eq!(inv.slots[27], before27);
        let cost = inv
            .anvil_craft_slots(26, 27, 28, None, &mut xp, false)
            .unwrap();
        assert_eq!(cost, 3);
        assert_eq!(xp.level, 2);
        assert_eq!(inv.slots[27].count, 0);
        assert_eq!(inv.slot_components[28].damage, None);

        // Grindstone combine of two damaged wooden pickaxes.
        for idx in [29, 30] {
            inv.slots[idx] = SimpleSlot {
                count: 1,
                item_id: id("minecraft:wooden_pickaxe"),
            };
            inv.slot_components[idx] = ItemComponentPatch {
                damage: Some(40),
                max_damage: Some(59),
                ..Default::default()
            };
        }
        let out = inv.grindstone_combine_slots(29, 30, 31).unwrap();
        assert_eq!(out.count, 1);
        assert_eq!(inv.slot_components[31].damage, Some(14));
        assert_eq!(inv.slots[29].count, 0);
        assert_eq!(inv.slots[30].count, 0);
    }

    #[test]
    fn shulker_open_close_roundtrip_conserves_and_rejects_stale() {
        let registries = extra_registries();
        let box_id = registries.item_by_name("minecraft:shulker_box").unwrap();
        let plank_id = registries.item_by_name("minecraft:oak_planks").unwrap();
        let mut inv = PlayerInventory::new_with_registries(Arc::clone(&registries));
        inv.slots[20] = SimpleSlot {
            count: 1,
            item_id: box_id,
        };

        // Stale open rejected; slot untouched.
        assert!(inv.open_shulker_box(inv.state_id + 1, 20).is_err());
        assert_eq!(inv.slots[20].item_id, box_id);
        // Stacked box rejected (shulker boxes do not stack).
        inv.slots[20].count = 2;
        assert!(inv.open_shulker_box(inv.state_id, 20).is_err());
        inv.slots[20].count = 1;

        let mut open = inv.open_shulker_box(inv.state_id, 20).unwrap();
        assert_eq!(inv.slots[20].count, 0);
        // Second open of the same (now empty) slot fails: no duplicate view.
        assert!(inv.open_shulker_box(inv.state_id, 20).is_err());

        open.contents.slots[0] = SimpleSlot {
            count: 7,
            item_id: plank_id,
        };
        open.contents.slots[26] = SimpleSlot {
            count: 64,
            item_id: plank_id,
        };
        // Close into an occupied slot fails and returns the open box intact.
        inv.slots[20] = SimpleSlot {
            count: 1,
            item_id: plank_id,
        };
        let returned = inv.close_shulker_box(inv.state_id, 20, open).unwrap_err();
        assert_eq!(returned.contents.slots[0].count, 7);
        inv.slots[20] = SimpleSlot::default();
        inv.close_shulker_box(inv.state_id, 20, returned).unwrap();
        assert_eq!(inv.slots[20].item_id, box_id);

        // Reopen: contents roundtrip exactly, box item preserved once.
        let reopened = inv.open_shulker_box(inv.state_id, 20).unwrap();
        assert_eq!(reopened.item.item_id, box_id);
        assert_eq!(reopened.item.count, 1);
        assert_eq!(reopened.contents.slots[0].count, 7);
        assert_eq!(reopened.contents.slots[26].count, 64);
        let total: i32 = reopened.contents.slots.iter().map(|s| s.count).sum();
        assert_eq!(total, 71);
    }
}

#[cfg(test)]
mod transaction_tests {
    use super::*;

    fn registries() -> Arc<Version26_3Registries> {
        Arc::new(
            Version26_3Registries::from_provider(
                Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        )
    }

    fn totals(
        inventories: &[&PlayerInventory],
        chest: &[SimpleSlot],
        dropped: &std::collections::BTreeMap<i32, i64>,
    ) -> std::collections::BTreeMap<i32, i64> {
        let mut map = std::collections::BTreeMap::new();
        for inv in inventories {
            for slot in inv.slots.iter().chain([&inv.carried]) {
                if slot.count > 0 {
                    *map.entry(slot.item_id).or_insert(0) += i64::from(slot.count);
                }
            }
        }
        for slot in chest {
            if slot.count > 0 {
                *map.entry(slot.item_id).or_insert(0) += i64::from(slot.count);
            }
        }
        for (item, count) in dropped {
            *map.entry(*item).or_insert(0) += count;
        }
        map
    }

    /// Deterministic xorshift (no wall clock, no flakiness).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: usize) -> usize {
            usize::try_from(self.next() % n as u64).unwrap_or(0)
        }
    }

    #[test]
    fn stale_state_and_malformed_clicks_are_rejected_without_mutation() {
        let registries = registries();
        let mut inv = PlayerInventory::new_with_registries(registries);
        let mut chest = vec![SimpleSlot::default(); 27];
        chest[0] = SimpleSlot {
            count: 7,
            item_id: 1,
        };
        let stale = inv.state_id.wrapping_sub(1);
        let before_slots = inv.slots.clone();
        let before_chest = chest.clone();
        assert_eq!(
            inv.apply_container_click(1, stale, 0, 0, 0, Some(&mut chest)),
            Err(())
        );
        assert_eq!(inv.slots, before_slots);
        assert_eq!(chest, before_chest);

        // Unknown mode / impossible button shape: rejected, no mutation.
        let sid = inv.state_id;
        assert_eq!(
            inv.apply_container_click(1, sid, 0, 0, 7, Some(&mut chest)),
            Err(())
        );
        assert_eq!(
            inv.apply_container_click(1, sid, 0, 9, 0, Some(&mut chest)),
            Err(())
        );
        assert_eq!(inv.slots, before_slots);
        assert_eq!(chest, before_chest);

        // Corrupted (oversized) container stack: rejected, no mutation.
        chest[0].count = 65;
        let sid = inv.state_id;
        assert_eq!(
            inv.apply_container_click(1, sid, 0, 0, 0, Some(&mut chest)),
            Err(())
        );
        assert_eq!(inv.slots, before_slots);
        chest[0].count = 7;

        // Furnace path shares the same guards.
        let mut furnace = [
            SimpleSlot {
                count: 3,
                item_id: 1,
            },
            SimpleSlot::default(),
            SimpleSlot::default(),
        ];
        assert_eq!(
            inv.apply_furnace_click(stale, 0, 0, 0, &mut furnace),
            Err(())
        );
        assert_eq!(furnace[0].count, 3);
        let sid = inv.state_id;
        assert_eq!(inv.apply_furnace_click(sid, 0, 0, 9, &mut furnace), Err(()));
        assert_eq!(furnace[0].count, 3);
    }

    #[test]
    fn non_27_slot_containers_use_the_same_engine_without_panic() {
        // A hopper-sized container (5 slots): player section starts at 5.
        let registries = registries();
        let mut inv = PlayerInventory::new_with_registries(registries);
        inv.slots[9] = SimpleSlot {
            count: 10,
            item_id: 1,
        };
        let mut hopper = vec![SimpleSlot::default(); 5];
        let sid = inv.state_id;
        // Player slot 9 lives at menu slot 5 + 0.
        assert_eq!(
            inv.apply_container_click(1, sid, 5, 0, 0, Some(&mut hopper)),
            Ok(false)
        );
        assert_eq!(inv.carried.count, 10);
        let sid = inv.state_id;
        assert_eq!(
            inv.apply_container_click(1, sid, 0, 0, 0, Some(&mut hopper)),
            Ok(true)
        );
        assert_eq!(hopper[0].count, 10);
        assert!(is_empty(inv.carried));
        // Shift-click the hopper stack back into the player section.
        let sid = inv.state_id;
        assert_eq!(
            inv.apply_container_click(1, sid, 0, 0, 1, Some(&mut hopper)),
            Ok(true)
        );
        assert_eq!(hopper[0].count, 0);
        let back: i32 = inv.slots.iter().map(|s| s.count).sum();
        assert_eq!(back, 10 + 64 + 64 + 64 + 64 + 16);
    }

    #[test]
    fn two_player_shared_chest_fuzz_conserves_every_item() {
        let registries = registries();
        let mut a = PlayerInventory::new_with_registries(Arc::clone(&registries));
        let mut b = PlayerInventory::new_with_registries(Arc::clone(&registries));
        a.slots[10] = SimpleSlot {
            count: 12,
            item_id: 7,
        };
        b.slots[11] = SimpleSlot {
            count: 5,
            item_id: 8,
        };
        b.carried = SimpleSlot {
            count: 3,
            item_id: 9,
        };
        let mut chest = vec![SimpleSlot::default(); 27];
        let mut chest_comps = vec![ItemComponentPatch::default(); 27];
        chest[3] = SimpleSlot {
            count: 20,
            item_id: 7,
        };
        chest[4] = SimpleSlot {
            count: 2,
            item_id: 8,
        };

        let mut rng = Rng(0xfeed_face_cafe_beef);
        let mut dropped = std::collections::BTreeMap::new();
        let initial = totals(&[&a, &b], &chest, &dropped);
        for step in 0..300 {
            let inv = if rng.below(2) == 0 { &mut a } else { &mut b };
            let slot = rng.below(27 + 36) as i16;
            let mode = [0i32, 1, 2, 4, 6][rng.below(5)];
            let button: i8 = match mode {
                2 => {
                    if rng.below(4) == 0 {
                        40
                    } else {
                        rng.below(9) as i8
                    }
                }
                6 => 0,
                _ => rng.below(2) as i8,
            };
            let sid = inv.state_id;
            // A stale id (the other player advanced nothing, but one tick back) is rejected.
            assert_eq!(
                inv.apply_container_click(
                    1,
                    sid.wrapping_sub(1),
                    slot,
                    button,
                    mode,
                    Some(&mut chest)
                ),
                Err(())
            );
            match inv.apply_container_click_with_drop(
                1,
                sid,
                slot,
                button,
                mode,
                Some((&mut chest, Some(&mut chest_comps))),
            ) {
                Ok((_, Some(drop))) => {
                    *dropped.entry(drop.item_id).or_insert(0) += i64::from(drop.count);
                }
                Ok(_) => {}
                Err(()) => panic!("step {step} rejected a well-formed click"),
            }
            assert_eq!(
                totals(&[&a, &b], &chest, &dropped),
                initial,
                "items leaked at step {step}"
            );
            for slot in chest.iter().chain(a.slots.iter()).chain(b.slots.iter()) {
                assert!((0..=64).contains(&slot.count));
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ReplaySnapshot {
        a_slots: Vec<SimpleSlot>,
        a_carried: SimpleSlot,
        b_slots: Vec<SimpleSlot>,
        b_carried: SimpleSlot,
        chest: Vec<SimpleSlot>,
        states: Vec<(bool, i32)>,
    }

    #[test]
    fn reopened_shared_chest_matches_from_scratch_replay() {
        let registries = registries();
        let script: Vec<(bool, i16, i8, i32)> = vec![
            (true, 30, 0, 0),
            (false, 3, 0, 0),
            (true, 0, 0, 0),
            (false, 5, 0, 1),
            (true, 10, 0, 2),
            (false, 33, 1, 4),
            (true, 12, 0, 6),
            (false, 40, 0, 1),
        ];
        let run = |registries: &Arc<Version26_3Registries>| {
            let mut a = PlayerInventory::new_with_registries(Arc::clone(registries));
            let mut b = PlayerInventory::new_with_registries(Arc::clone(registries));
            let mut chest = vec![SimpleSlot::default(); 27];
            chest[0] = SimpleSlot {
                count: 9,
                item_id: 3,
            };
            chest[1] = SimpleSlot {
                count: 4,
                item_id: 4,
            };
            let mut states = Vec::new();
            for &(first, slot, button, mode) in &script {
                let inv = if first { &mut a } else { &mut b };
                states.push((first, inv.state_id));
                let _ = inv.apply_container_click(
                    1,
                    inv.state_id,
                    slot,
                    button,
                    mode,
                    Some(&mut chest),
                );
            }
            ReplaySnapshot {
                a_slots: a.slots,
                a_carried: a.carried,
                b_slots: b.slots,
                b_carried: b.carried,
                chest,
                states,
            }
        };
        let first = run(&registries);
        let replay = run(&registries);
        assert_eq!(first, replay, "click handling must be deterministic");
        // Reopening the saved chest in a fresh inventory takes its items out.
        let mut reopened = PlayerInventory::new_with_registries(Arc::clone(&registries));
        let mut chest = first.chest.clone();
        chest[0] = SimpleSlot {
            count: 3,
            item_id: 3,
        };
        let sid = reopened.state_id;
        assert_eq!(
            reopened.apply_container_click(1, sid, 0, 0, 1, Some(&mut chest)),
            Ok(true)
        );
        assert_eq!(chest[0].count, 0);
    }
}
