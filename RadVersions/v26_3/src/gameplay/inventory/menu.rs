//! Generic conserving menu transaction engine for opened containers.
//!
//! One [`MenuTransaction`] models one player's view of one open menu:
//! the menu-owned container slots first, then the 36 player-section slots
//! (main inventory `9..=35`, hotbar `36..=44`, in that order), the cursor
//! and the offhand. Clicks are validated against window id, `state_id`,
//! slot bounds, button/mode shape and per-slot roles before anything is
//! mutated, so a stale or forged packet can never move items.
//!
//! Every accepted click only *moves* stacks between those slots (or
//! drops them, returned in [`ClickOutcome::dropped`]): the item multiset
//! is conserved by construction, which is the anti-dupe invariant. The
//! only exceptions are creative clone clicks, which are gated behind
//! [`MenuTransaction::set_creative`].
//!
//! The engine is deliberately independent of the packet layout in
//! `RadCore`; `net::play::containers` is the integration point that maps a
//! `ContainerClick` onto [`MenuTransaction::click`] and forwards the
//! returned drop stack to the world.
//!
//! Stack limits are per item: callers that know an item's resource name
//! register the limit from
//! [`max_stack_size_for_item`](super::loot_and_clicks::max_stack_size_for_item)
//! via [`MenuTransaction::set_stack_limit`]. Items without a registered
//! limit fall back to [`MAX_MENU_STACK`], because this packet-level engine
//! deliberately holds no item registry of its own.

use rad_core::packet::play::{ItemComponentPatch, ItemStack, SimpleSlot};

use super::PlayerInventory;
use super::loot_and_clicks::ContainerKind;

/// Player-section slots sent with every opened menu (main inventory then hotbar).
pub const PLAYER_SECTION_SLOTS: usize = 36;
/// First player inventory slot covered by the player section.
pub const PLAYER_SECTION_INVENTORY_START: usize = 9;
/// Offhand inventory slot, reachable through the swap-with-offhand button.
pub const OFFHAND_INVENTORY_SLOT: usize = 45;
/// Largest stack the engine will ever store in one slot.
pub const MAX_MENU_STACK: i32 = 64;

/// What a click may do with one slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotRole {
    /// Items may be placed into and taken out of the slot.
    Normal,
    /// Result/preview slot: items may only be taken out.
    Output,
    /// Payment slot (beacon): items may be placed and taken.
    Payment,
    /// Slot is not clickable.
    Locked,
}

/// A rejected menu click. Rejections never mutate the transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuError {
    /// The click carried an outdated container state id.
    StaleState {
        /// State id the transaction expects.
        expected: i32,
        /// State id carried by the click.
        actual: i32,
    },
    /// The click targeted another window.
    WrongWindow {
        /// Window id of the transaction.
        expected: i32,
        /// Window id carried by the click.
        actual: i32,
    },
    /// Slot index outside the menu (other than the `-999` outside slot).
    OutOfBounds {
        /// Slot carried by the click.
        slot: i16,
        /// Number of slots in the menu.
        total: usize,
    },
    /// Button is not valid for the click mode.
    InvalidButton {
        /// Click mode.
        mode: i32,
        /// Click button.
        button: i8,
    },
    /// Click mode is not supported by the engine.
    UnsupportedMode(i32),
    /// The slot's role forbids this operation.
    SlotRejected {
        /// Flat menu slot index.
        slot: usize,
        /// Role that rejected it.
        role: SlotRole,
    },
    /// A slot or the cursor holds an impossible stack (negative,
    /// oversized, or an item id without a count).
    CorruptedStack {
        /// Slot index (`slots.len()` is the cursor, `slots.len() + 1` the offhand).
        index: usize,
    },
}

/// Result of an accepted click.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClickOutcome {
    /// Whether a slot or the cursor changed.
    pub changed: bool,
    /// Stack the click dropped into the world; the caller spawns it.
    pub dropped: Option<ItemStack>,
}

/// One player's transactional view of one open menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuTransaction {
    kind: ContainerKind,
    window_id: i32,
    state_id: i32,
    container_slots: usize,
    slots: Vec<SimpleSlot>,
    components: Vec<ItemComponentPatch>,
    carried: SimpleSlot,
    carried_components: ItemComponentPatch,
    offhand: SimpleSlot,
    offhand_components: ItemComponentPatch,
    /// Per-item stack limits; items without an entry use [`MAX_MENU_STACK`].
    stack_limits: std::collections::BTreeMap<i32, i32>,
    creative: bool,
}

const fn is_empty(slot: SimpleSlot) -> bool {
    slot.count <= 0 || slot.item_id <= 0
}

const fn valid_stack(slot: SimpleSlot, max_stack: i32) -> bool {
    slot.count >= 0 && slot.count <= max_stack && (slot.count == 0 || slot.item_id > 0)
}

const fn valid_button(mode: i32, button: i8) -> bool {
    match mode {
        0 | 1 | 4 => button == 0 || button == 1,
        2 => matches!(button, 0..=8 | 40),
        3 => matches!(button, 0..=2),
        6 => button == 0,
        _ => false,
    }
}

impl MenuTransaction {
    /// Creates an empty transaction for `kind` on `window_id`.
    ///
    /// The player window ([`ContainerKind::Player`]) has no menu-owned
    /// slots: the generic engine covers its 36 main+hotbar slots while
    /// the special craft-grid/armour/offhand slots stay in
    /// [`PlayerInventory`].
    #[must_use]
    pub fn new(kind: ContainerKind, window_id: i32) -> Self {
        let container_slots = match kind {
            ContainerKind::Player => 0,
            _ => kind.slot_count(),
        };
        let total = container_slots + PLAYER_SECTION_SLOTS;
        Self {
            kind,
            window_id,
            state_id: 0,
            container_slots,
            slots: vec![SimpleSlot::default(); total],
            components: vec![ItemComponentPatch::default(); total],
            carried: SimpleSlot::default(),
            carried_components: ItemComponentPatch::default(),
            offhand: SimpleSlot::default(),
            offhand_components: ItemComponentPatch::default(),
            stack_limits: std::collections::BTreeMap::new(),
            creative: false,
        }
    }

    /// Creates a transaction whose player section, cursor and offhand are
    /// copied from `inventory`, sharing its state id.
    #[must_use]
    pub fn from_inventory(
        kind: ContainerKind,
        window_id: i32,
        inventory: &PlayerInventory,
    ) -> Self {
        let mut tx = Self::new(kind, window_id);
        tx.state_id = inventory.state_id;
        for i in 0..PLAYER_SECTION_SLOTS {
            let inv_idx = PLAYER_SECTION_INVENTORY_START + i;
            tx.slots[tx.container_slots + i] = inventory.slots[inv_idx];
            tx.components[tx.container_slots + i] = inventory.slot_components[inv_idx].clone();
        }
        tx.carried = inventory.carried;
        tx.carried_components = inventory.carried_components.clone();
        tx.offhand = inventory.slots[OFFHAND_INVENTORY_SLOT];
        tx.offhand_components = inventory.slot_components[OFFHAND_INVENTORY_SLOT].clone();
        tx
    }

    /// Copies the player section, cursor and offhand back into
    /// `inventory`, and shares this transaction's state id with it.
    pub fn sync_to_inventory(&mut self, inventory: &mut PlayerInventory) {
        for i in 0..PLAYER_SECTION_SLOTS {
            let inv_idx = PLAYER_SECTION_INVENTORY_START + i;
            inventory.slots[inv_idx] = self.slots[self.container_slots + i];
            inventory.slot_components[inv_idx] = self.components[self.container_slots + i].clone();
        }
        inventory.slots[OFFHAND_INVENTORY_SLOT] = self.offhand;
        inventory.slot_components[OFFHAND_INVENTORY_SLOT] = self.offhand_components.clone();
        inventory.carried = self.carried;
        inventory.carried_components = self.carried_components.clone();
        inventory.state_id = self.state_id;
    }

    /// Menu kind.
    #[must_use]
    pub const fn kind(&self) -> ContainerKind {
        self.kind
    }

    /// Window id this transaction is bound to.
    #[must_use]
    pub const fn window_id(&self) -> i32 {
        self.window_id
    }

    /// Current state id (advanced by every mutating click).
    #[must_use]
    pub const fn state_id(&self) -> i32 {
        self.state_id
    }

    /// Number of menu-owned container slots.
    #[must_use]
    pub const fn container_slots(&self) -> usize {
        self.container_slots
    }

    /// Container slots plus the 36 player-section slots.
    #[must_use]
    pub fn total_slots(&self) -> usize {
        self.slots.len()
    }

    /// Slot at flat menu index `idx`.
    #[must_use]
    pub fn slot(&self, idx: usize) -> Option<SimpleSlot> {
        self.slots.get(idx).copied()
    }

    /// Components at flat menu index `idx`.
    #[must_use]
    pub fn components(&self, idx: usize) -> Option<&ItemComponentPatch> {
        self.components.get(idx)
    }

    /// Cursor stack.
    #[must_use]
    pub const fn carried(&self) -> SimpleSlot {
        self.carried
    }

    /// Cursor components.
    #[must_use]
    pub fn carried_components(&self) -> &ItemComponentPatch {
        &self.carried_components
    }

    /// Offhand stack tracked for swap clicks.
    #[must_use]
    pub const fn offhand(&self) -> SimpleSlot {
        self.offhand
    }

    /// Grants or revokes creative clone clicks (mode `3`).
    pub fn set_creative(&mut self, creative: bool) {
        self.creative = creative;
    }

    /// Container slice (menu-owned slots only).
    #[must_use]
    pub fn container_slots_slice(&self) -> &[SimpleSlot] {
        &self.slots[..self.container_slots]
    }

    /// Mutable container slice for the network sync layer; callers must
    /// keep every stack within `0..=MAX_MENU_STACK` (and within the slot's
    /// per-item limit, see [`Self::stack_limit`]) and must call
    /// [`Self::bump_state_id`] once after writing, so in-flight clicks
    /// carrying the pre-mutation state id are rejected.
    pub fn container_slots_slice_mut(&mut self) -> &mut [SimpleSlot] {
        &mut self.slots[..self.container_slots]
    }

    /// Advances the state id after an externally visible container
    /// mutation.
    ///
    /// Accepted clicks and [`Self::set_container_slot`] bump it
    /// automatically; callers writing through
    /// [`Self::container_slots_slice_mut`] must call this once after their
    /// batch of writes (the slice cannot bump it while borrowed).
    pub fn bump_state_id(&mut self) {
        self.state_id = self.state_id.wrapping_add(1);
    }

    /// Maximum stack size enforced for `item_id` (defaults to [`MAX_MENU_STACK`]).
    #[must_use]
    pub fn stack_limit(&self, item_id: i32) -> i32 {
        self.stack_limits
            .get(&item_id)
            .copied()
            .unwrap_or(MAX_MENU_STACK)
    }

    /// Registers the stack limit for `item_id`, clamped to `1..=MAX_MENU_STACK`.
    ///
    /// Callers resolve the item id to a resource name and pass
    /// [`max_stack_size_for_item`](super::loot_and_clicks::max_stack_size_for_item)
    /// so ender pearls (`16`), tools (`1`), etc. never over-stack. Set
    /// limits before seeding slots: an already oversized stack is rejected
    /// by the next click validation.
    pub fn set_stack_limit(&mut self, item_id: i32, limit: i32) {
        if item_id <= 0 {
            return;
        }
        self.stack_limits
            .insert(item_id, limit.clamp(1, MAX_MENU_STACK));
    }

    /// Sets one container slot (out-of-range or invalid stacks are ignored).
    ///
    /// A successful write bumps the state id; a write of the current
    /// contents is a no-op and does not.
    pub fn set_container_slot(
        &mut self,
        idx: usize,
        slot: SimpleSlot,
        components: ItemComponentPatch,
    ) -> bool {
        if idx >= self.container_slots || !valid_stack(slot, self.stack_limit(slot.item_id)) {
            return false;
        }
        if self.slots[idx] == slot && self.components[idx] == components {
            return true;
        }
        self.slots[idx] = slot;
        self.components[idx] = components;
        self.bump_state_id();
        true
    }

    /// Role of flat menu slot `idx` (`Normal` for the player section).
    #[must_use]
    pub fn role_of(&self, idx: usize) -> SlotRole {
        if idx >= self.container_slots {
            return SlotRole::Normal;
        }
        container_role(self.kind, idx)
    }

    /// Item-id totals over every slot, cursor and offhand (the multiset
    /// the conservation invariant is checked against).
    #[must_use]
    pub fn item_totals(&self) -> std::collections::BTreeMap<i32, i64> {
        let mut totals = std::collections::BTreeMap::new();
        for slot in self.slots.iter().chain([&self.carried, &self.offhand]) {
            if slot.count > 0 {
                *totals.entry(slot.item_id).or_insert(0) += i64::from(slot.count);
            }
        }
        totals
    }

    fn validate_stacks(&self) -> Result<(), MenuError> {
        for (i, slot) in self.slots.iter().enumerate() {
            if !valid_stack(*slot, self.stack_limit(slot.item_id)) {
                return Err(MenuError::CorruptedStack { index: i });
            }
        }
        if !valid_stack(self.carried, self.stack_limit(self.carried.item_id)) {
            return Err(MenuError::CorruptedStack {
                index: self.slots.len(),
            });
        }
        if !valid_stack(self.offhand, self.stack_limit(self.offhand.item_id)) {
            return Err(MenuError::CorruptedStack {
                index: self.slots.len() + 1,
            });
        }
        Ok(())
    }

    /// Applies one serverbound `ContainerClick`.
    ///
    /// Rejects (without any mutation) clicks with a stale `state_id`, a
    /// foreign `window_id`, an out-of-range slot, or a button/mode shape
    /// the engine does not implement. `slot == -999` clicks outside the
    /// window and drops the cursor stack as vanilla does.
    ///
    /// # Errors
    ///
    /// Returns [`MenuError`] when the click is stale, forged or malformed.
    pub fn click(
        &mut self,
        window_id: i32,
        state_id: i32,
        slot: i16,
        button: i8,
        mode: i32,
    ) -> Result<ClickOutcome, MenuError> {
        if window_id != self.window_id {
            return Err(MenuError::WrongWindow {
                expected: self.window_id,
                actual: window_id,
            });
        }
        if state_id != self.state_id {
            return Err(MenuError::StaleState {
                expected: self.state_id,
                actual: state_id,
            });
        }
        self.validate_stacks()?;
        if slot == -999 {
            return self.click_outside(button, mode);
        }
        let Ok(idx) = usize::try_from(slot) else {
            return Err(MenuError::OutOfBounds {
                slot,
                total: self.slots.len(),
            });
        };
        if idx >= self.slots.len() {
            return Err(MenuError::OutOfBounds {
                slot,
                total: self.slots.len(),
            });
        }
        if !matches!(mode, 0 | 1 | 2 | 3 | 4 | 6) {
            return Err(MenuError::UnsupportedMode(mode));
        }
        if !valid_button(mode, button) {
            return Err(MenuError::InvalidButton { mode, button });
        }
        let outcome = match mode {
            0 => self.mode_pickup(idx, button)?,
            1 => self.mode_quick_move(idx)?,
            2 => self.mode_swap(idx, button)?,
            3 => self.mode_clone(idx)?,
            4 => self.mode_throw(idx, button)?,
            6 => self.mode_collect(idx)?,
            other => return Err(MenuError::UnsupportedMode(other)),
        };
        if outcome.changed {
            self.bump_state_id();
        }
        Ok(outcome)
    }

    /// Closes the menu: returns the cursor stack the caller must drop (or
    /// insert back into the world) and clears it.
    pub fn close(&mut self) -> Option<ItemStack> {
        if is_empty(self.carried) {
            self.carried = SimpleSlot::default();
            self.carried_components = ItemComponentPatch::default();
            return None;
        }
        let dropped = ItemStack {
            count: self.carried.count,
            item_id: self.carried.item_id,
            components: std::mem::take(&mut self.carried_components),
        };
        self.carried = SimpleSlot::default();
        self.bump_state_id();
        Some(dropped)
    }

    fn click_outside(&mut self, button: i8, mode: i32) -> Result<ClickOutcome, MenuError> {
        if mode != 0 {
            return Err(MenuError::UnsupportedMode(mode));
        }
        if button != 0 && button != 1 {
            return Err(MenuError::InvalidButton { mode, button });
        }
        if is_empty(self.carried) {
            return Ok(ClickOutcome::default());
        }
        let count = if button == 1 { 1 } else { self.carried.count };
        let dropped = ItemStack {
            count,
            item_id: self.carried.item_id,
            components: self.carried_components.clone(),
        };
        self.carried.count -= count;
        if self.carried.count <= 0 {
            self.carried = SimpleSlot::default();
            self.carried_components = ItemComponentPatch::default();
        }
        self.bump_state_id();
        Ok(ClickOutcome {
            changed: true,
            dropped: Some(dropped),
        })
    }

    fn mode_pickup(&mut self, idx: usize, button: i8) -> Result<ClickOutcome, MenuError> {
        let role = self.role_of(idx);
        if role == SlotRole::Locked {
            return Err(MenuError::SlotRejected { slot: idx, role });
        }
        let target_limit = self.stack_limit(self.slots[idx].item_id);
        let carried_limit = self.stack_limit(self.carried.item_id);
        let Self {
            slots,
            components,
            carried,
            carried_components,
            ..
        } = self;
        let target = &mut slots[idx];
        let target_comp = &mut components[idx];
        let mut changed = false;

        if is_empty(*carried) {
            if is_empty(*target) {
                return Ok(ClickOutcome::default());
            }
            let take = if button == 1 && target.count > 1 {
                (target.count + 1) / 2
            } else {
                target.count
            };
            *carried = SimpleSlot {
                item_id: target.item_id,
                count: take,
            };
            *carried_components = target_comp.clone();
            target.count -= take;
            if target.count == 0 {
                *target = SimpleSlot::default();
                *target_comp = ItemComponentPatch::default();
            }
            changed = true;
        } else if is_empty(*target) {
            if role == SlotRole::Output {
                return Err(MenuError::SlotRejected { slot: idx, role });
            }
            let place = if button == 1 {
                1
            } else {
                carried.count.min(carried_limit)
            };
            *target = SimpleSlot {
                item_id: carried.item_id,
                count: place,
            };
            *target_comp = carried_components.clone();
            carried.count -= place;
            if carried.count <= 0 {
                *carried = SimpleSlot::default();
                *carried_components = ItemComponentPatch::default();
            }
            changed = true;
        } else if target.item_id == carried.item_id && *target_comp == *carried_components {
            if role == SlotRole::Output {
                // Taking from a result slot into a compatible cursor.
                let space = carried_limit - carried.count;
                let take = if button == 1 {
                    1.min(space)
                } else {
                    target.count.min(space)
                };
                if take > 0 {
                    carried.count += take;
                    target.count -= take;
                    if target.count == 0 {
                        *target = SimpleSlot::default();
                        *target_comp = ItemComponentPatch::default();
                    }
                    changed = true;
                }
            } else {
                let space = target_limit - target.count;
                let take = if button == 1 {
                    1.min(space)
                } else {
                    carried.count.min(space)
                };
                if take > 0 {
                    target.count += take;
                    carried.count -= take;
                    if carried.count <= 0 {
                        *carried = SimpleSlot::default();
                        *carried_components = ItemComponentPatch::default();
                    }
                    changed = true;
                }
            }
        } else if button == 0 {
            if role == SlotRole::Output {
                return Err(MenuError::SlotRejected { slot: idx, role });
            }
            std::mem::swap(target, carried);
            std::mem::swap(target_comp, carried_components);
            changed = true;
        }
        Ok(ClickOutcome {
            changed,
            dropped: None,
        })
    }

    fn capacity_in(
        &self,
        range: std::ops::Range<usize>,
        item: SimpleSlot,
        comp: &ItemComponentPatch,
    ) -> i32 {
        let limit = self.stack_limit(item.item_id);
        let mut capacity = 0;
        for idx in range {
            let slot = self.slots[idx];
            let role = self.role_of(idx);
            if !matches!(role, SlotRole::Normal | SlotRole::Payment) {
                continue;
            }
            if is_empty(slot) {
                capacity += limit;
            } else if slot.item_id == item.item_id
                && self.components[idx] == *comp
                && slot.count < limit
            {
                capacity += limit - slot.count;
            }
        }
        capacity
    }

    fn fill_in(
        &mut self,
        range: std::ops::Range<usize>,
        item: &mut SimpleSlot,
        comp: &ItemComponentPatch,
    ) {
        let limit = self.stack_limit(item.item_id);
        for idx in range.clone() {
            if item.count <= 0 {
                return;
            }
            let role = self.role_of(idx);
            if !matches!(role, SlotRole::Normal | SlotRole::Payment) {
                continue;
            }
            if !is_empty(self.slots[idx])
                && self.slots[idx].item_id == item.item_id
                && self.components[idx] == *comp
                && self.slots[idx].count < limit
            {
                let add = item.count.min(limit - self.slots[idx].count);
                self.slots[idx].count += add;
                item.count -= add;
            }
        }
        for idx in range {
            if item.count <= 0 {
                return;
            }
            let role = self.role_of(idx);
            if !matches!(role, SlotRole::Normal | SlotRole::Payment) {
                continue;
            }
            if is_empty(self.slots[idx]) {
                let add = item.count.min(limit);
                self.slots[idx] = SimpleSlot {
                    item_id: item.item_id,
                    count: add,
                };
                self.components[idx] = comp.clone();
                item.count -= add;
            }
        }
    }

    fn mode_quick_move(&mut self, idx: usize) -> Result<ClickOutcome, MenuError> {
        let role = self.role_of(idx);
        if role == SlotRole::Locked {
            return Err(MenuError::SlotRejected { slot: idx, role });
        }
        let item = self.slots[idx];
        if is_empty(item) {
            return Ok(ClickOutcome::default());
        }
        let comp = self.components[idx].clone();
        let range = if idx < self.container_slots {
            self.container_slots..self.slots.len()
        } else if self.container_slots == 0 {
            // Player window: route between main inventory and hotbar.
            let player_idx = idx;
            if player_idx < 27 {
                self.container_slots + 27..self.slots.len()
            } else {
                self.container_slots..self.container_slots + 27
            }
        } else {
            0..self.container_slots
        };
        if self.capacity_in(range.clone(), item, &comp) < item.count {
            return Ok(ClickOutcome::default());
        }
        let mut remaining = item;
        self.fill_in(range, &mut remaining, &comp);
        if remaining.count > 0 {
            return Ok(ClickOutcome::default());
        }
        self.slots[idx] = SimpleSlot::default();
        self.components[idx] = ItemComponentPatch::default();
        Ok(ClickOutcome {
            changed: true,
            dropped: None,
        })
    }

    fn mode_swap(&mut self, idx: usize, button: i8) -> Result<ClickOutcome, MenuError> {
        let role = self.role_of(idx);
        if role == SlotRole::Locked {
            return Err(MenuError::SlotRejected { slot: idx, role });
        }
        if button == 40 {
            // Offhand swap: the offhand is tracked beside the slot vector,
            // not at flat menu index `OFFHAND_INVENTORY_SLOT`, which does
            // not even exist in menus with fewer than 46 slots.
            if role == SlotRole::Output && !is_empty(self.offhand) {
                return Err(MenuError::SlotRejected { slot: idx, role });
            }
            std::mem::swap(&mut self.slots[idx], &mut self.offhand);
            std::mem::swap(&mut self.components[idx], &mut self.offhand_components);
        } else {
            let other = self.container_slots + 27 + usize::from(button as u8);
            if other == idx {
                return Ok(ClickOutcome::default());
            }
            if role == SlotRole::Output && !is_empty(self.slots[other]) {
                return Err(MenuError::SlotRejected { slot: idx, role });
            }
            self.slots.swap(idx, other);
            self.components.swap(idx, other);
        }
        Ok(ClickOutcome {
            changed: true,
            dropped: None,
        })
    }

    fn mode_clone(&mut self, idx: usize) -> Result<ClickOutcome, MenuError> {
        if !self.creative {
            return Err(MenuError::UnsupportedMode(3));
        }
        let role = self.role_of(idx);
        if role == SlotRole::Locked {
            return Err(MenuError::SlotRejected { slot: idx, role });
        }
        let stack = self.slots[idx];
        if is_empty(stack) {
            return Ok(ClickOutcome::default());
        }
        self.carried = SimpleSlot {
            item_id: stack.item_id,
            count: self.stack_limit(stack.item_id),
        };
        self.carried_components = self.components[idx].clone();
        Ok(ClickOutcome {
            changed: true,
            dropped: None,
        })
    }

    fn mode_throw(&mut self, idx: usize, button: i8) -> Result<ClickOutcome, MenuError> {
        let role = self.role_of(idx);
        if role == SlotRole::Locked {
            return Err(MenuError::SlotRejected { slot: idx, role });
        }
        let stack = self.slots[idx];
        if is_empty(stack) {
            return Ok(ClickOutcome::default());
        }
        let count = if button == 1 { stack.count } else { 1 };
        let dropped = ItemStack {
            count,
            item_id: stack.item_id,
            components: self.components[idx].clone(),
        };
        self.slots[idx].count -= count;
        if self.slots[idx].count == 0 {
            self.slots[idx] = SimpleSlot::default();
            self.components[idx] = ItemComponentPatch::default();
        }
        Ok(ClickOutcome {
            changed: true,
            dropped: Some(dropped),
        })
    }

    fn mode_collect(&mut self, _idx: usize) -> Result<ClickOutcome, MenuError> {
        let limit = self.stack_limit(self.carried.item_id);
        if is_empty(self.carried) || self.carried.count >= limit {
            return Ok(ClickOutcome::default());
        }
        let item_id = self.carried.item_id;
        let comp = self.carried_components.clone();
        let mut changed = false;
        for idx in 0..self.slots.len() {
            if self.carried.count >= limit {
                break;
            }
            if matches!(self.role_of(idx), SlotRole::Output | SlotRole::Locked) {
                continue;
            }
            if !is_empty(self.slots[idx])
                && self.slots[idx].item_id == item_id
                && self.components[idx] == comp
            {
                let take = (limit - self.carried.count).min(self.slots[idx].count);
                self.carried.count += take;
                self.slots[idx].count -= take;
                if self.slots[idx].count == 0 {
                    self.slots[idx] = SimpleSlot::default();
                    self.components[idx] = ItemComponentPatch::default();
                }
                changed = true;
            }
        }
        Ok(ClickOutcome {
            changed,
            dropped: None,
        })
    }
}

/// Role of container slot `idx` for `kind`.
fn container_role(kind: ContainerKind, idx: usize) -> SlotRole {
    use ContainerKind as K;
    match kind {
        K::CraftingTable if idx == 0 => SlotRole::Output,
        K::Furnace | K::BlastFurnace | K::Smoker if idx == 2 => SlotRole::Output,
        K::Anvil | K::Grindstone | K::CartographyTable | K::Merchant if idx == 2 => {
            SlotRole::Output
        }
        K::SmithingTable | K::Loom if idx == 3 => SlotRole::Output,
        K::Stonecutter if idx == 1 => SlotRole::Output,
        K::Beacon => SlotRole::Payment,
        _ => SlotRole::Normal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(item_id: i32, count: i32) -> SimpleSlot {
        SimpleSlot { item_id, count }
    }

    fn uniform_patch(name: &str) -> ItemComponentPatch {
        ItemComponentPatch {
            custom_name: Some(name.to_owned()),
            ..Default::default()
        }
    }

    /// Deterministic xorshift for the fuzz sequences (no wall clock).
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
    fn every_vanilla_menu_kind_has_a_layout() {
        use ContainerKind as K;
        for kind in [
            K::Player,
            K::Chest,
            K::DoubleChest,
            K::Barrel,
            K::EnderChest,
            K::ShulkerBox,
            K::Hopper,
            K::Dispenser,
            K::Dropper,
            K::Crafter,
            K::Furnace,
            K::BlastFurnace,
            K::Smoker,
            K::BrewingStand,
            K::EnchantingTable,
            K::Anvil,
            K::SmithingTable,
            K::Stonecutter,
            K::Grindstone,
            K::CartographyTable,
            K::Loom,
            K::Merchant,
            K::Beacon,
            K::Lectern,
            K::CraftingTable,
        ] {
            let tx = MenuTransaction::new(kind, 1);
            let expected = match kind {
                K::Player => 36,
                K::Chest | K::Barrel | K::EnderChest | K::ShulkerBox => 27 + 36,
                K::DoubleChest => 54 + 36,
                K::Hopper => 5 + 36,
                K::Dispenser | K::Dropper | K::Crafter => 9 + 36,
                K::Furnace | K::BlastFurnace | K::Smoker => 3 + 36,
                K::BrewingStand => 5 + 36,
                K::EnchantingTable => 2 + 36,
                K::Anvil | K::Grindstone | K::CartographyTable | K::Merchant => 3 + 36,
                K::SmithingTable | K::Loom => 4 + 36,
                K::Stonecutter => 2 + 36,
                K::Beacon | K::Lectern => 1 + 36,
                K::CraftingTable => 10 + 36,
            };
            assert_eq!(tx.total_slots(), expected, "{kind:?}");
            assert_eq!(tx.container_slots() + PLAYER_SECTION_SLOTS, expected);
        }
    }

    #[test]
    fn stale_state_wrong_window_and_bad_shape_are_rejected_without_mutation() {
        let mut tx = MenuTransaction::new(ContainerKind::Chest, 1);
        tx.set_container_slot(0, stack(10, 5), ItemComponentPatch::default());
        let state = tx.state_id();
        let before = tx.clone();
        assert_eq!(
            tx.click(1, 999, 0, 0, 0),
            Err(MenuError::StaleState {
                expected: state,
                actual: 999
            })
        );
        assert_eq!(tx, before);
        assert_eq!(
            tx.click(2, state, 0, 0, 0),
            Err(MenuError::WrongWindow {
                expected: 1,
                actual: 2
            })
        );
        assert_eq!(tx, before);
        assert_eq!(
            tx.click(1, state, 999, 0, 0),
            Err(MenuError::OutOfBounds {
                slot: 999,
                total: 63
            })
        );
        assert_eq!(tx, before);
        assert_eq!(
            tx.click(1, state, 0, 7, 0),
            Err(MenuError::InvalidButton { mode: 0, button: 7 })
        );
        assert_eq!(tx, before);
        assert_eq!(
            tx.click(1, state, 0, 0, 5),
            Err(MenuError::UnsupportedMode(5))
        );
        assert_eq!(tx, before);
    }

    #[test]
    fn corrupted_stacks_are_rejected() {
        let mut tx = MenuTransaction::new(ContainerKind::Hopper, 1);
        tx.set_container_slot(0, stack(10, 5), ItemComponentPatch::default());
        // Bypass the validated setter the way a desynced store could.
        tx.slots[1] = stack(10, 65);
        assert_eq!(
            tx.click(1, tx.state_id(), 0, 0, 0),
            Err(MenuError::CorruptedStack { index: 1 })
        );
    }

    #[test]
    fn offhand_swap_on_small_menu_is_in_bounds() {
        // Regression: button 40 used to index flat slot 45, which does not
        // exist in a 39-slot furnace menu (3 container + 36 player slots).
        let mut tx = MenuTransaction::new(ContainerKind::Furnace, 1);
        assert_eq!(tx.total_slots(), 39);
        let out = tx.click(1, 0, 2, 40, 2).unwrap();
        assert!(out.changed);

        // The clicked slot swaps with the tracked offhand stack.
        tx.set_container_slot(0, stack(5, 3), ItemComponentPatch::default());
        tx.offhand = stack(9, 1);
        let state = tx.state_id();
        let out = tx.click(1, state, 0, 40, 2).unwrap();
        assert!(out.changed);
        assert_eq!(tx.offhand().item_id, 5);
        assert_eq!(tx.slot(0).unwrap().item_id, 9);
    }

    #[test]
    fn offhand_swap_uses_offhand_not_flat_slot_45() {
        // Flat menu slot 45 in a chest menu is a player-section slot (the
        // offhand is tracked separately); the self-swap guard must not
        // treat it as the offhand.
        let mut tx = MenuTransaction::new(ContainerKind::Chest, 1);
        let idx = OFFHAND_INVENTORY_SLOT;
        assert!(idx < tx.total_slots());
        tx.slots[idx] = stack(7, 2);
        tx.offhand = stack(8, 1);
        let out = tx.click(1, 0, idx as i16, 40, 2).unwrap();
        assert!(out.changed);
        assert_eq!(tx.slot(idx).unwrap().item_id, 8);
        assert_eq!(tx.offhand().item_id, 7);
    }

    #[test]
    fn container_mutations_bump_state_id_and_stale_clicks_are_rejected() {
        let mut tx = MenuTransaction::new(ContainerKind::Furnace, 1);
        let initial = tx.state_id();
        assert!(tx.set_container_slot(0, stack(10, 1), ItemComponentPatch::default()));
        assert_eq!(tx.state_id(), initial.wrapping_add(1));
        // Rewriting the same contents is not an externally visible mutation.
        assert!(tx.set_container_slot(0, stack(10, 1), ItemComponentPatch::default()));
        assert_eq!(tx.state_id(), initial.wrapping_add(1));

        let before = tx.clone();
        assert_eq!(
            tx.click(1, initial, 0, 0, 0),
            Err(MenuError::StaleState {
                expected: before.state_id(),
                actual: initial
            })
        );
        assert_eq!(tx, before);

        // The sync path writes through the slice and bumps explicitly.
        tx.container_slots_slice_mut()[1] = stack(11, 2);
        tx.bump_state_id();
        let stale = before.state_id();
        assert!(matches!(
            tx.click(1, stale, 0, 0, 0),
            Err(MenuError::StaleState { .. })
        ));
        // A click carrying the current state still applies.
        let out = tx.click(1, tx.state_id(), 0, 0, 0).unwrap();
        assert!(out.changed);
    }

    #[test]
    fn per_item_stack_limits_bound_validation_merge_and_clone() {
        use super::super::loot_and_clicks::max_stack_size_for_item;
        let mut tx = MenuTransaction::new(ContainerKind::Chest, 1);
        let pearl = 1000;
        tx.set_stack_limit(
            pearl,
            i32::from(max_stack_size_for_item("minecraft:ender_pearl")),
        );
        assert_eq!(tx.stack_limit(pearl), 16);
        assert!(!tx.set_container_slot(0, stack(pearl, 17), ItemComponentPatch::default()));
        assert!(tx.set_container_slot(0, stack(pearl, 10), ItemComponentPatch::default()));

        // A merge into a nearly full slot stops at the per-item limit.
        tx.slots[0] = stack(pearl, 10);
        tx.carried = stack(pearl, 10);
        let state = tx.state_id();
        let _ = tx.click(1, state, 0, 0, 0).unwrap();
        assert_eq!(tx.slot(0).unwrap().count, 16);
        assert_eq!(tx.carried().count, 4);

        // Creative clone caps at the per-item limit, not the global one.
        tx.set_creative(true);
        let state = tx.state_id();
        let _ = tx.click(1, state, 0, 0, 3).unwrap();
        assert_eq!(tx.carried().count, 16);

        // A one-per-slot item cannot merge at all.
        let sword = 1001;
        tx.set_stack_limit(
            sword,
            i32::from(max_stack_size_for_item("minecraft:diamond_sword")),
        );
        tx.slots[1] = stack(sword, 1);
        tx.carried = stack(sword, 1);
        let state = tx.state_id();
        let _ = tx.click(1, state, 1, 0, 0).unwrap();
        assert_eq!(tx.slot(1).unwrap().count, 1);
        assert_eq!(tx.carried().count, 1);
    }

    #[test]
    fn output_slots_accept_takes_but_never_placements() {
        let mut tx = MenuTransaction::new(ContainerKind::Anvil, 1);
        tx.set_container_slot(2, stack(20, 2), ItemComponentPatch::default());
        tx.carried = stack(30, 3);
        let before = tx.clone();
        assert_eq!(
            tx.click(1, tx.state_id(), 2, 0, 0),
            Err(MenuError::SlotRejected {
                slot: 2,
                role: SlotRole::Output
            })
        );
        assert_eq!(tx, before);
        // Taking the result into an empty cursor is fine.
        tx.carried = SimpleSlot::default();
        let outcome = tx.click(1, tx.state_id(), 2, 0, 0).unwrap();
        assert!(outcome.changed);
        assert_eq!(tx.carried(), stack(20, 2));
        assert!(is_empty(tx.slot(2).unwrap()));
    }

    #[test]
    fn quick_move_routes_container_to_player_and_back() {
        let mut tx = MenuTransaction::new(ContainerKind::Hopper, 1);
        tx.set_container_slot(0, stack(10, 40), ItemComponentPatch::default());
        let out = tx.click(1, tx.state_id(), 0, 0, 1).unwrap();
        assert!(out.changed);
        assert!(is_empty(tx.slot(0).unwrap()));
        let player_total: i32 = (tx.container_slots()..tx.total_slots())
            .map(|i| tx.slot(i).unwrap().count)
            .sum();
        assert_eq!(player_total, 40);
        // Shift-click the first player slot back into the hopper.
        let out = tx
            .click(1, tx.state_id(), tx.container_slots() as i16, 0, 1)
            .unwrap();
        assert!(out.changed);
        assert_eq!(tx.slot(0).unwrap().count, 40);
    }

    #[test]
    fn quick_move_is_all_or_nothing_when_target_is_full() {
        let mut tx = MenuTransaction::new(ContainerKind::Hopper, 1);
        for i in 0..tx.total_slots() {
            if i < 5 {
                continue;
            }
            tx.slots[i] = stack(50 + i as i32, 64);
        }
        tx.set_container_slot(0, stack(10, 40), ItemComponentPatch::default());
        let before = tx.clone();
        let out = tx.click(1, tx.state_id(), 0, 0, 1).unwrap();
        assert!(!out.changed);
        assert_eq!(tx, before);
    }

    #[test]
    fn conservation_fuzz_over_every_menu() {
        use ContainerKind as K;
        for kind in [
            K::Chest,
            K::DoubleChest,
            K::Hopper,
            K::Dispenser,
            K::Furnace,
            K::Anvil,
            K::SmithingTable,
            K::Stonecutter,
            K::Grindstone,
            K::Loom,
            K::Merchant,
            K::Beacon,
            K::BrewingStand,
            K::EnchantingTable,
            K::CraftingTable,
            K::Player,
        ] {
            let mut rng = Rng(0x1234_5678_9abc_def0);
            let mut tx = MenuTransaction::new(kind, 1);
            let container = tx.container_slots();
            // Seed a few container and player slots.
            for i in 0..container.min(6) {
                tx.set_container_slot(
                    i,
                    stack(1 + i as i32, 1 + (i as i32 % 64)),
                    ItemComponentPatch::default(),
                );
            }
            for i in 0..6 {
                let idx = container + i * 5;
                if idx < tx.total_slots() {
                    tx.slots[idx] = stack(100 + i as i32, 10 + i as i32);
                }
            }
            let mut dropped = std::collections::BTreeMap::new();
            let initial = tx.item_totals();
            for step in 0..400 {
                let slot = rng.below(tx.total_slots()) as i16;
                let mode = [0usize, 1, 2, 4, 6][rng.below(5)];
                let button: i8 = match mode {
                    2 => {
                        if rng.below(4) == 0 {
                            40
                        } else {
                            (rng.below(9)) as i8
                        }
                    }
                    6 => 0,
                    _ => (rng.below(2)) as i8,
                };
                let state = tx.state_id();
                let before = tx.clone();
                match tx.click(1, state, slot, button, mode as i32) {
                    Ok(outcome) => {
                        if let Some(drop) = outcome.dropped {
                            *dropped.entry(drop.item_id).or_insert(0) += i64::from(drop.count);
                        }
                    }
                    Err(MenuError::SlotRejected { .. }) => {
                        assert_eq!(tx, before, "rejected click must not mutate");
                    }
                    Err(other) => panic!("menu {kind:?} step {step}: {other:?}"),
                }
                for i in 0..tx.total_slots() {
                    let s = tx.slot(i).unwrap();
                    assert!((0..=MAX_MENU_STACK).contains(&s.count), "{kind:?} slot {i}");
                    assert!(s.count == 0 || s.item_id > 0);
                }
                assert!((0..=MAX_MENU_STACK).contains(&tx.carried().count));
                let mut totals = tx.item_totals();
                for (item, count) in &dropped {
                    *totals.entry(*item).or_insert(0) += count;
                }
                assert_eq!(totals, initial, "menu {kind:?} step {step} leaked items");
            }
        }
    }

    #[test]
    fn components_never_merge_across_different_patches() {
        let mut tx = MenuTransaction::new(ContainerKind::Chest, 1);
        let patch_a = uniform_patch("A");
        let patch_b = uniform_patch("B");
        tx.set_container_slot(0, stack(10, 5), patch_a.clone());
        tx.carried = stack(10, 5);
        tx.carried_components = patch_b.clone();
        let _ = tx.click(1, tx.state_id(), 0, 0, 0).unwrap();
        // Different components: the click swaps instead of merging.
        assert_eq!(tx.slot(0).unwrap().count, 5);
        assert_eq!(tx.components(0), Some(&patch_b));
        assert_eq!(tx.carried().count, 5);
        assert_eq!(tx.carried_components(), &patch_a);
    }

    #[test]
    fn close_drops_cursor_and_clears_state() {
        let mut tx = MenuTransaction::new(ContainerKind::Barrel, 1);
        tx.carried = stack(7, 3);
        tx.carried_components = uniform_patch("kept");
        let state = tx.state_id();
        let dropped = tx.close().unwrap();
        assert_eq!(dropped.count, 3);
        assert_eq!(dropped.components.custom_name.as_deref(), Some("kept"));
        assert!(is_empty(tx.carried()));
        assert!(tx.carried_components().is_empty());
        assert_eq!(tx.state_id(), state + 1);
        assert!(tx.close().is_none());
    }

    #[test]
    fn creative_clone_is_gated_and_offhand_swap_works() {
        let mut tx = MenuTransaction::new(ContainerKind::Chest, 1);
        tx.set_container_slot(0, stack(10, 1), ItemComponentPatch::default());
        assert_eq!(
            tx.click(1, tx.state_id(), 0, 2, 3),
            Err(MenuError::UnsupportedMode(3))
        );
        tx.set_creative(true);
        let out = tx.click(1, tx.state_id(), 0, 2, 3).unwrap();
        assert!(out.changed);
        assert_eq!(tx.carried().count, MAX_MENU_STACK);

        tx.offhand = stack(99, 4);
        let hotbar = tx.container_slots() + 27;
        tx.slots[hotbar] = stack(77, 2);
        let out = tx.click(1, tx.state_id(), hotbar as i16, 40, 2).unwrap();
        assert!(out.changed);
        assert_eq!(tx.offhand().item_id, 77);
        assert_eq!(tx.slot(hotbar).unwrap().item_id, 99);
    }

    #[test]
    fn inventory_roundtrip_conserves_and_shares_state() {
        let registries = std::sync::Arc::new(
            crate::registries::Version26_3Registries::from_provider(
                std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .unwrap(),
        );
        let mut inv = PlayerInventory::new_with_registries(registries);
        inv.slots[10] = stack(4, 12);
        inv.slots[36] = stack(5, 7);
        inv.slots[OFFHAND_INVENTORY_SLOT] = stack(6, 1);
        let mut tx = MenuTransaction::from_inventory(ContainerKind::Merchant, 9, &inv);
        assert_eq!(tx.state_id(), inv.state_id);
        assert_eq!(tx.slot(tx.container_slots() + 1).unwrap().count, 12);
        assert_eq!(tx.offhand().item_id, 6);
        // Move a stack within the player section, then sync back.
        let from = tx.container_slots() + 1;
        let to = tx.container_slots();
        let carried_before = tx.carried();
        tx.slots[to] = tx.slots[from];
        tx.slots[from] = carried_before;
        tx.sync_to_inventory(&mut inv);
        assert_eq!(inv.slots[9].count, 12);
        assert_eq!(inv.slots[10].count, 0);
        assert_eq!(inv.state_id, tx.state_id());
    }

    #[test]
    fn deterministic_replay_from_same_initial_state() {
        let mut script = Vec::new();
        let mut rng = Rng(42);
        {
            let mut tx = MenuTransaction::new(ContainerKind::Dispenser, 1);
            for i in 0..4 {
                tx.set_container_slot(i, stack(i as i32 + 1, 8), ItemComponentPatch::default());
            }
            for _ in 0..50 {
                let slot = rng.below(tx.total_slots()) as i16;
                let mode = [0usize, 1, 2, 4][rng.below(4)];
                let button = (rng.below(2)) as i8;
                let state = tx.state_id();
                let _ = tx.click(1, state, slot, button, mode as i32);
                script.push((slot, button, mode as i32, state));
            }
            // Replay from a fresh transaction with the same seed data.
            let mut replay = MenuTransaction::new(ContainerKind::Dispenser, 1);
            for i in 0..4 {
                replay.set_container_slot(i, stack(i as i32 + 1, 8), ItemComponentPatch::default());
            }
            for (slot, button, mode, state) in &script {
                assert_eq!(replay.state_id(), *state);
                let _ = replay.click(1, *state, *slot, *button, *mode);
            }
            assert_eq!(tx.slots, replay.slots);
            assert_eq!(tx.carried(), replay.carried());
        }
    }
}
