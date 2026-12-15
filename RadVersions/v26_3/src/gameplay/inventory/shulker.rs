//! Shulker box storage with a single-owner transfer invariant.
//!
//! `ItemComponentPatch` (RadCore) has no container component, so a placed
//! shulker's contents cannot ride on the item stack itself yet. Instead the
//! contents have exactly one owner at any time:
//!
//! * closed: contents live in [`PlayerInventory::shulker_boxes`] keyed by the
//!   inventory slot holding the (single, unstacked) shulker item;
//! * open: [`PlayerInventory::open_shulker_box`] clears that slot and hands
//!   the contents plus the box item itself to the caller as an
//!   [`OpenShulkerBox`]; [`PlayerInventory::close_shulker_box`] requires the
//!   slot to still be empty, so the same box can never be opened twice or
//!   overwritten by a stale viewer — no duplication, no loss. On any failure
//!   the caller keeps owning the open box unchanged.
//!
//! Persisting `shulker_boxes` into an item container component is
//! coordinator/RadCore work once that component exists.

use rad_core::packet::play::{ItemComponentPatch, SimpleSlot};

use super::{PlayerInventory, is_empty};

/// Number of slots in a shulker box.
pub const SHULKER_BOX_SLOTS: usize = 27;

/// Contents of one shulker box (slots + per-slot components).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShulkerBoxState {
    /// The 27 box slots.
    pub slots: [SimpleSlot; SHULKER_BOX_SLOTS],
    /// Per-slot components.
    pub components: [ItemComponentPatch; SHULKER_BOX_SLOTS],
}

/// A shulker box currently out of its inventory slot (single owner).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenShulkerBox {
    /// The box item removed from the slot (count `1`).
    pub item: SimpleSlot,
    /// Components of the box item.
    pub item_components: ItemComponentPatch,
    /// Box contents while open.
    pub contents: ShulkerBoxState,
}

/// Returns `true` when `item_name` is any shulker box item.
#[must_use]
pub fn is_shulker_box_name(item_name: &str) -> bool {
    item_name == "minecraft:shulker_box" || item_name.ends_with("_shulker_box")
}

impl PlayerInventory {
    /// Opens the shulker box in `box_idx`: takes the single box item out of
    /// the slot and returns it with its contents. Fails (without mutating)
    /// when the state id is stale, the slot is out of bounds, holds a stack,
    /// or does not hold a shulker box.
    #[allow(clippy::result_unit_err)]
    pub fn open_shulker_box(
        &mut self,
        expected_state_id: i32,
        box_idx: usize,
    ) -> Result<OpenShulkerBox, ()> {
        if expected_state_id != self.state_id
            || box_idx >= self.slots.len()
            || self.slots[box_idx].count != 1
        {
            return Err(());
        }
        let name = self.registries.item_name_by_id(self.slots[box_idx].item_id);
        if !name.is_some_and(is_shulker_box_name) {
            return Err(());
        }
        let item = self.slots[box_idx];
        let item_components = std::mem::take(&mut self.slot_components[box_idx]);
        self.slots[box_idx] = SimpleSlot::default();
        let contents = self.shulker_boxes.remove(&box_idx).unwrap_or_default();
        self.state_id = self.state_id.wrapping_add(1);
        Ok(OpenShulkerBox {
            item,
            item_components,
            contents,
        })
    }

    /// Closes an open shulker box back into `box_idx`, consuming the
    /// [`OpenShulkerBox`]. Fails without mutating anything when the state id
    /// is stale or the slot is no longer empty; in that case the caller
    /// still owns the open box (pass it back in after freeing the slot).
    #[allow(clippy::result_large_err)]
    pub fn close_shulker_box(
        &mut self,
        expected_state_id: i32,
        box_idx: usize,
        open: OpenShulkerBox,
    ) -> Result<(), OpenShulkerBox> {
        if expected_state_id != self.state_id
            || box_idx >= self.slots.len()
            || !is_empty(self.slots[box_idx])
            || open.item.count != 1
            || !self
                .registries
                .item_name_by_id(open.item.item_id)
                .is_some_and(is_shulker_box_name)
        {
            return Err(open);
        }
        self.slots[box_idx] = open.item;
        self.slot_components[box_idx] = open.item_components;
        self.shulker_boxes.insert(box_idx, open.contents);
        self.state_id = self.state_id.wrapping_add(1);
        Ok(())
    }
}
