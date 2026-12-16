//! Merchant (villager trade) window: session state, open on villager
//! interact, slot clicks routed through
//! `VillagerMerchant::execute_trade_with_inventory`, and close cleanup
//! returning placed payment stacks to the player (or the ground).
//!
//! Protocol notes / coordinator reports:
//! - Wave 21: RadCore now has `MerchantOffers` (clientbound `0x35`) and
//!   `SelectTrade` (serverbound `0x34`) packet types (IDs/layout
//!   confirmed from in-repo jar metadata; see the RadCore type docs).
//!   This module sends the offer list on window open and after every
//!   merchant click (covering trade uses and level-up unlocks), and
//!   applies a client `SelectTrade` selection as the preferred offer
//!   for the output preview. The pre-existing slot-matching flow is
//!   kept as the fallback when no (usable) selection is present, so
//!   clients that never send select-trade keep working unchanged.
//! - Restocks triggered outside this module (world-tick restock paths
//!   have no per-session hook here) do not push a fresh offer list;
//!   the next click/open resends it. Reported to the coordinator.
//! - Menu type: there is no `MenuIds::merchant` field to reuse —
//!   `MenuIds` lives in `RadVersions/v26_3/src/registries.rs` (outside
//!   this wave's ownership) and RadCore's `RegistryProvider` exposes
//!   only `menu_by_name`. The merchant menu *type* ID is therefore
//!   resolved via `provider.menu_by_name("minecraft:merchant")` with a
//!   furnace fallback only for synthetic test registries that lack it,
//!   as before.
//! - Hotbar-swap clicks (mode 2) inside the merchant window are
//!   ignored (content is resent); shift-click on the output slot
//!   trades repeatedly while inputs still match; shift-click on an
//!   input slot returns its stack, on a player slot moves the stack
//!   into the first matching payment slot.
//! - Item components on payment stacks are not preserved across the
//!   merchant slots (same limitation as the furnace input slots).

use super::*;
use crate::gameplay::inventory::apply_pickup_or_place;
use crate::gameplay::villager::{VillagerMerchant, VillagerProfession};
use rad_core::packet::play::SimpleSlot;
use std::cell::{Cell, RefCell};

/// Per-session merchant window state (one local per play connection).
pub struct MerchantSession {
    /// Villager entity ID this window trades with.
    pub villager_id: i32,
    /// `[input A, input B, output preview]`. Interior mutability lets
    /// the three trade callbacks share the slots sequentially.
    slots: RefCell<[SimpleSlot; 3]>,
    /// Offer index the client selected via `SelectTrade` (preferred for
    /// the output preview when its inputs still fit).
    preferred: Cell<Option<usize>>,
}

impl MerchantSession {
    /// New empty session (no payment placed, no preview).
    #[must_use]
    pub fn new(villager_id: i32) -> Self {
        Self {
            villager_id,
            slots: RefCell::new([SimpleSlot::default(); 3]),
            preferred: Cell::new(None),
        }
    }

    /// Records the client's `SelectTrade` offer index (preferred preview).
    pub fn select_trade(&self, item: i32) {
        self.preferred.set(usize::try_from(item).ok());
    }

    /// Current `[input A, input B, output]` trio.
    #[must_use]
    pub fn slots(&self) -> [SimpleSlot; 3] {
        *self.slots.borrow()
    }

    fn slot_count(&self, slot: usize, item_id: i32) -> i32 {
        let slots = self.slots.borrow();
        if slots[slot].item_id == item_id {
            slots[slot].count
        } else {
            0
        }
    }

    /// Recomputes the output preview (slot 2) from placed inputs:
    /// first offer whose `buy_a` fits slot 0 and whose `buy_b` (if any)
    /// fits slot 1, when still available. Returns the matched index.
    pub fn refresh_preview(
        &self,
        merchant: &VillagerMerchant,
        registries: &crate::registries::Version26_3Registries,
    ) -> Option<usize> {
        let fits = |offer: &crate::gameplay::villager::MerchantOffer| {
            if !offer.is_available() {
                return false;
            }
            let slot_fits = |slot: usize, item: &str, count: i32| {
                registries
                    .item_by_name(item)
                    .is_some_and(|id| id > 0 && self.slot_count(slot, id) >= count)
            };
            slot_fits(0, offer.buy_a.item_name, offer.buy_a.count)
                && offer
                    .buy_b
                    .as_ref()
                    .is_none_or(|buy_b| slot_fits(1, buy_b.item_name, buy_b.count))
        };
        // The client-selected offer wins when its inputs still fit;
        // otherwise fall back to the first fitting offer (clients that
        // never send SelectTrade keep the pre-Wave-21 behaviour).
        let matched = self
            .preferred
            .get()
            .filter(|&index| merchant.offers.get(index).is_some_and(fits))
            .or_else(|| merchant.offers.iter().position(fits));
        let mut slots = self.slots.borrow_mut();
        slots[2] = match matched {
            Some(index) => {
                let sell = &merchant.offers[index].sell;
                match registries.item_by_name(sell.item_name) {
                    Some(item_id) if item_id > 0 => SimpleSlot {
                        count: sell.count,
                        item_id,
                    },
                    _ => SimpleSlot::default(),
                }
            }
            None => SimpleSlot::default(),
        };
        matched
    }
}

fn profession_title(profession: VillagerProfession) -> String {
    profession
        .resource_name()
        .strip_prefix("minecraft:")
        .unwrap_or("villager")
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Sends the villager's offer list (`MerchantOffers`, Wave 21). Offers
/// whose items do not resolve in the registries are skipped (the
/// client cannot display them anyway); `out_of_stock` mirrors
/// `is_available`, and `can_restock` reflects the daily restock budget.
fn send_merchant_offers(
    merchant: &VillagerMerchant,
    registries: &crate::registries::Version26_3Registries,
    tx: &OutboundSender,
) {
    let resolve = |name: &str| registries.item_by_name(name).filter(|id| *id > 0);
    let convert_cost = |trade: &crate::gameplay::villager::TradeItem| {
        resolve(trade.item_name).map(|item_id| rad_core::packet::play::MerchantItemCost {
            item_id,
            count: trade.count,
            components: Default::default(),
        })
    };
    let mut offers = Vec::with_capacity(merchant.offers.len());
    for offer in &merchant.offers {
        let (Some(cost_a), Some(sell)) =
            (convert_cost(&offer.buy_a), resolve(offer.sell.item_name))
        else {
            continue;
        };
        offers.push(rad_core::packet::play::MerchantOffer {
            cost_a,
            result: rad_core::packet::play::ItemStack {
                count: offer.sell.count,
                item_id: sell,
                components: Default::default(),
            },
            cost_b: offer.buy_b.as_ref().and_then(convert_cost),
            out_of_stock: !offer.is_available(),
            uses: offer.uses,
            max_uses: offer.max_uses,
            xp: offer.villager_xp,
            special_price_diff: 0,
            price_multiplier: 0.0,
            demand: 0,
        });
    }
    let pkt = rad_core::packet::play::MerchantOffers {
        container_id: VarInt(crate::gameplay::inventory::MERCHANT_WINDOW_ID),
        offers,
        villager_level: VarInt(i32::from(merchant.level)),
        villager_xp: VarInt(merchant.xp),
        show_progress: true,
        can_restock: merchant.restocks_today < 2,
    };
    if let Ok(bytes) = encode_to_bytes(&pkt) {
        let _ = tx.try_send(bytes);
    }
}

fn send_merchant_content(
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
    tx: &OutboundSender,
    session: &MerchantSession,
) {
    let pkt = lock_or_recover(inventory).to_merchant_container_set_content(
        crate::gameplay::inventory::MERCHANT_WINDOW_ID,
        session.slots(),
    );
    if let Ok(bytes) = encode_to_bytes(&pkt) {
        let _ = tx.try_send(bytes);
    }
}

/// Returns payment stacks placed in `session` to the player's
/// inventory (sync form used when replacing a session or disconnecting;
/// overflow that cannot fit is left behind — callers that can await
/// should prefer [`close_merchant`], which drops overflow instead).
pub fn return_inputs_to_inventory(
    session: &MerchantSession,
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
) {
    let mut inv = lock_or_recover(inventory);
    for slot in session.slots()[..2].iter() {
        if slot.item_id > 0 && slot.count > 0 {
            let _ = inv.give_item(slot.item_id, slot.count);
        }
    }
}

/// Handles a right-click interact on a villager mob: opens the merchant
/// window when the target is a villager kind in reach/LOS. Returns
/// `true` when the window was opened (caller then skips feeding).
#[allow(clippy::too_many_arguments)]
pub fn handle_villager_interact(
    state: &Arc<ServerState>,
    entity_id: i32,
    target_id: i32,
    cur_dim: crate::world::worldgen::DimensionId,
    cur_x: f64,
    cur_y: f64,
    cur_z: f64,
    cur_yaw: f32,
    cur_pitch: f32,
    game_mode: u8,
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
    tx: &OutboundSender,
    session: &mut Option<MerchantSession>,
) -> bool {
    let eye = [cur_x, cur_y + EYE_HEIGHT, cur_z];
    let look = look_direction(cur_yaw, cur_pitch);
    let in_reach = {
        let entities = state.entities.read();
        entities.get(target_id).is_some_and(|mob| {
            mob.dimension == cur_dim && mob.kind == crate::gameplay::entity::MobKind::Villager && {
                let (half_width, height) = mob.kind.dimensions();
                let (min, max) = entity_box_bounds(mob.x, mob.y, mob.z, half_width, height);
                interaction_in_reach(eye, look, min, max, game_mode)
                    && !interaction_los_blocked(state, cur_dim, eye, min, max, None)
            }
        })
    };
    if !in_reach {
        return false;
    }
    // Replacing an open session returns its payment stacks first.
    if session.is_some() {
        let previous = session.take().expect("checked some");
        return_inputs_to_inventory(&previous, inventory);
    }
    // Mobs spawned without merchant state (direct `spawn_mob` paths)
    // get an unemployed merchant: the window opens with no offers
    // until a profession is assigned (`/villager` summon inserts a
    // Farmer merchant, profession changes go through `claim_workstation`).
    let merchant = {
        let mut villagers = state.villagers.write();
        villagers
            .entry(target_id)
            .or_insert_with(|| VillagerMerchant::new(VillagerProfession::Unemployed))
            .clone()
    };
    let new_session = MerchantSession::new(target_id);
    new_session.refresh_preview(&merchant, &state.registries);
    // Menu type: real registries resolve `minecraft:merchant`; the
    // furnace fallback only fires for synthetic test registries that
    // do not carry the entry (see module docs / coordinator report).
    let window_type = state
        .registries
        .provider()
        .menu_by_name("minecraft:merchant")
        .unwrap_or(state.registries.menus.furnace);
    if let Ok(open_bytes) = encode_to_bytes(&OpenScreen {
        window_id: VarInt(crate::gameplay::inventory::MERCHANT_WINDOW_ID),
        window_type: VarInt(window_type),
        title: rad_core::nbt::NbtTag::String(profession_title(merchant.profession)),
    }) {
        let _ = tx.try_send(open_bytes);
    }
    let _ = entity_id;
    send_merchant_content(inventory, tx, &new_session);
    send_merchant_offers(&merchant, &state.registries, tx);
    *session = Some(new_session);
    true
}

/// One trade attempt against the session's placed inputs through
/// `execute_trade_with_inventory`. Payment is consumed from the
/// merchant input slots; the reward goes to the player inventory;
/// refunds (reward could not be given) return to the merchant slots
/// the payment just vacated, conserving items. Returns `true` on a
/// completed trade.
fn trade_once(
    state: &Arc<ServerState>,
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
    session: &MerchantSession,
) -> bool {
    let merchant_snapshot = {
        let villagers = state.villagers.read();
        villagers.get(&session.villager_id).cloned()
    };
    let Some(merchant_snapshot) = merchant_snapshot else {
        return false;
    };
    let Some(offer_index) = session.refresh_preview(&merchant_snapshot, &state.registries) else {
        return false;
    };
    let registries = &state.registries;
    let slots = &session.slots;
    let reward_given = Cell::new(false);
    let result = {
        let mut villagers = state.villagers.write();
        let Some(merchant) = villagers.get_mut(&session.villager_id) else {
            return false;
        };
        merchant.execute_trade_with_inventory(
            offer_index,
            |item, count| {
                let Some(item_id) = registries.item_by_name(item).filter(|id| *id > 0) else {
                    return false;
                };
                let borrowed = slots.borrow();
                borrowed[..2]
                    .iter()
                    .filter(|s| s.item_id == item_id)
                    .map(|s| s.count)
                    .sum::<i32>()
                    >= count
            },
            |item, count| {
                let Some(item_id) = registries.item_by_name(item).filter(|id| *id > 0) else {
                    return false;
                };
                let mut borrowed = slots.borrow_mut();
                let mut remaining = count;
                for slot in borrowed[..2].iter_mut() {
                    if remaining <= 0 {
                        break;
                    }
                    if slot.item_id == item_id && slot.count > 0 {
                        let take = remaining.min(slot.count);
                        slot.count -= take;
                        if slot.count <= 0 {
                            *slot = SimpleSlot::default();
                        }
                        remaining -= take;
                    }
                }
                remaining <= 0
            },
            |item, count| {
                let Some(item_id) = registries.item_by_name(item).filter(|id| *id > 0) else {
                    return false;
                };
                if reward_given.replace(true) {
                    // Refund path: back into the merchant input slots
                    // the payment was just consumed from.
                    let mut borrowed = slots.borrow_mut();
                    let target = (0..2)
                        .find(|&i| {
                            borrowed[i].item_id == item_id
                                && borrowed[i].count > 0
                                && borrowed[i].count < 64
                        })
                        .or_else(|| (0..2).find(|&i| borrowed[i].item_id <= 0));
                    return match target {
                        Some(i) => {
                            let slot = &mut borrowed[i];
                            let add = count.min(64 - slot.count.max(0));
                            if slot.item_id <= 0 {
                                *slot = SimpleSlot {
                                    item_id,
                                    count: add,
                                };
                            } else {
                                slot.count += add;
                            }
                            add >= count
                        }
                        None => lock_or_recover(inventory).give_item(item_id, count),
                    };
                }
                lock_or_recover(inventory).give_item(item_id, count)
            },
        )
    };
    result.is_ok()
}

/// Closes the merchant session: placed payment returns to the player
/// inventory, overflow drops at the player's feet. No-op without a
/// session.
pub async fn close_merchant(
    state: &Arc<ServerState>,
    entity_id: i32,
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
    tx: &OutboundSender,
    session: &mut Option<MerchantSession>,
) {
    let Some(old) = session.take() else {
        return;
    };
    for slot in old.slots()[..2].iter() {
        if slot.item_id <= 0 || slot.count <= 0 {
            continue;
        }
        let placed = lock_or_recover(inventory).give_item(slot.item_id, slot.count);
        if !placed {
            let (pdim, px, py, pz) = {
                let players = state.players.read();
                players.get(&entity_id).map_or(
                    (
                        crate::world::worldgen::DimensionId::Overworld,
                        0.0,
                        64.0,
                        0.0,
                    ),
                    |p| (p.dimension, p.x, p.y, p.z),
                )
            };
            let stack = rad_core::packet::play::ItemStack {
                count: slot.count,
                item_id: slot.item_id,
                components: Default::default(),
            };
            if spawn_and_broadcast_dropped_item(
                state,
                pdim,
                [px, py + 1.32, pz],
                [0.0, 0.1, 0.0],
                stack.clone(),
                40,
            )
            .await
            .is_none()
            {
                let mut remaining = stack;
                lock_or_recover(inventory).insert_item_stack(&mut remaining);
            }
        }
    }
    sync_player_inventory(state, entity_id, inventory, tx).await;
}

/// Handles one `ContainerClick` inside the merchant window. Clicks
/// outside the handled modes/slots (`-999`, hotbar swap) are ignored
/// here (content resent); the caller may fall through instead.
#[allow(clippy::too_many_arguments)]
pub async fn handle_merchant_click(
    state: &Arc<ServerState>,
    entity_id: i32,
    cur_x: f64,
    cur_y: f64,
    cur_z: f64,
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
    tx: &OutboundSender,
    session: &mut Option<MerchantSession>,
    click: ContainerClick,
) {
    let Some(active) = session.as_ref() else {
        return;
    };
    // Stay-in-reach check (eye -> villager AABB), mirroring containers:
    // walking away closes the window and returns placed payment.
    let (cur_dim, game_mode) = {
        let players = state.players.read();
        players
            .get(&entity_id)
            .map_or((crate::world::worldgen::DimensionId::Overworld, 0u8), |p| {
                (p.dimension, p.game_mode)
            })
    };
    let eye = [cur_x, cur_y + EYE_HEIGHT, cur_z];
    let villager_in_reach = {
        let entities = state.entities.read();
        entities.get(active.villager_id).is_some_and(|mob| {
            if mob.dimension != cur_dim {
                return false;
            }
            let (half_width, height) = mob.kind.dimensions();
            let (min, max) = entity_box_bounds(mob.x, mob.y, mob.z, half_width, height);
            let closest = closest_point_on_box(eye, min, max);
            let reach = interaction_reach(game_mode);
            (closest[0] - eye[0]).powi(2)
                + (closest[1] - eye[1]).powi(2)
                + (closest[2] - eye[2]).powi(2)
                <= reach * reach
        })
    };
    if !villager_in_reach {
        close_merchant(state, entity_id, inventory, tx, session).await;
        return;
    }
    let expected_state = lock_or_recover(inventory).state_id;
    if click.state_id.0 != expected_state {
        send_merchant_content(inventory, tx, active);
        return;
    }
    let Ok(slot_idx) = usize::try_from(click.slot) else {
        send_merchant_content(inventory, tx, active);
        return;
    };
    match click.mode.0 {
        0 if slot_idx < 2 => {
            let mut inv = lock_or_recover(inventory);
            let mut slots = active.slots.borrow_mut();
            apply_pickup_or_place(&mut slots[slot_idx], &mut inv.carried, click.button);
            inv.state_id = inv.state_id.wrapping_add(1);
        }
        0 if slot_idx == 2 => {
            let _ = trade_once(state, inventory, active);
        }
        0 if (3..39).contains(&slot_idx) => {
            // Player section: delegate to the window-0 click machinery
            // (pickup/place with components) at inventory slot 9+.
            let pidx = 9 + (slot_idx - 3);
            let _ = lock_or_recover(inventory).apply_container_click_with_drop(
                0,
                expected_state,
                pidx as i16,
                click.button,
                0,
                None,
            );
        }
        1 if slot_idx == 2 => {
            // Shift-click output: trade repeatedly while inputs match.
            for _ in 0..64 {
                if !trade_once(state, inventory, active) {
                    break;
                }
            }
        }
        1 if slot_idx < 2 => {
            let stack = active.slots.borrow()[slot_idx];
            if stack.item_id > 0 && stack.count > 0 {
                let placed = lock_or_recover(inventory).give_item(stack.item_id, stack.count);
                if placed {
                    active.slots.borrow_mut()[slot_idx] = SimpleSlot::default();
                }
            }
            lock_or_recover(inventory).state_id =
                lock_or_recover(inventory).state_id.wrapping_add(1);
        }
        1 if (3..39).contains(&slot_idx) => {
            // Shift-click player stack into the first payment slot that
            // is empty or already holds the same item.
            let pidx = 9 + (slot_idx - 3);
            let mut inv = lock_or_recover(inventory);
            let item = inv.slots[pidx];
            if item.item_id > 0 && item.count > 0 {
                let mut slots = active.slots.borrow_mut();
                let target = (0..2)
                    .find(|&i| {
                        slots[i].item_id == item.item_id
                            && slots[i].count > 0
                            && slots[i].count < 64
                    })
                    .or_else(|| (0..2).find(|&i| slots[i].item_id <= 0))
                    .map(|i| &mut slots[i]);
                if let Some(slot) = target {
                    let add = item.count.min(64 - slot.count.max(0));
                    if slot.item_id <= 0 {
                        *slot = SimpleSlot {
                            item_id: item.item_id,
                            count: add,
                        };
                    } else {
                        slot.count += add;
                    }
                    inv.slots[pidx].count -= add;
                    if inv.slots[pidx].count <= 0 {
                        inv.slots[pidx] = SimpleSlot::default();
                        inv.slot_components[pidx] = Default::default();
                    }
                    inv.state_id = inv.state_id.wrapping_add(1);
                }
            }
        }
        _ => {}
    }
    if let Some(merchant) = state.villagers.read().get(&active.villager_id).cloned() {
        active.refresh_preview(&merchant, &state.registries);
        // Uses/level-up may have changed the offer list: resend it.
        send_merchant_offers(&merchant, &state.registries, tx);
    }
    send_merchant_content(inventory, tx, active);
    sync_player_inventory(state, entity_id, inventory, tx).await;
}
