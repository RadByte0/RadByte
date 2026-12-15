//! ContainerClick and ContainerClose packet handlers.

use super::*;
use crate::world::worldgen::DimensionId;

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_container_click(
    state: &Arc<ServerState>,
    entity_id: i32,
    _player_uuid: Uuid,
    cur_x: f64,
    cur_y: f64,
    cur_z: f64,
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
    tx: &OutboundSender,
    open_chest_pos: &mut Option<(DimensionId, i32, i32, i32)>,
    open_furnace_pos: &mut Option<(DimensionId, i32, i32, i32)>,
    open_merchant: &mut Option<super::merchant::MerchantSession>,
    click: ContainerClick,
) {
    // Dead/spectator actors cannot manipulate containers (plan 6.6,
    // same predicate as mining/attack guards in play/mod.rs).
    let (actor_inactive, game_mode) = {
        let players = state.players.read();
        players.get(&entity_id).map_or((true, 0), |p| {
            (actor_inactive(p.dead, p.game_mode), p.game_mode)
        })
    };
    if actor_inactive {
        return;
    }
    // Merchant window: clicks route to the trade handler; clicking any
    // other window closes the merchant session (payment returned).
    if click.window_id.0 == crate::gameplay::inventory::MERCHANT_WINDOW_ID {
        if open_merchant.is_some() {
            super::merchant::handle_merchant_click(
                state,
                entity_id,
                cur_x,
                cur_y,
                cur_z,
                inventory,
                tx,
                open_merchant,
                click,
            )
            .await;
        }
        return;
    }
    if open_merchant.is_some() {
        super::merchant::close_merchant(state, entity_id, inventory, tx, open_merchant).await;
    }
    let is_craft3x3 = click.window_id.0 == crate::gameplay::inventory::CRAFTING_WINDOW_ID;
    let is_furnace = click.window_id.0 == crate::gameplay::inventory::FURNACE_WINDOW_ID;
    let cur_dim = state
        .players
        .read()
        .get(&entity_id)
        .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
            p.dimension
        });
    // Reach check (plan 6.2, same convention as UseItemOn): a container
    // left open must stay within mode reach (eye -> container AABB) of
    // the player, else clicks are dropped and the open position is
    // forgotten. No look/LOS check here: an open GUI legitimately stays
    // usable while looking away, as in vanilla.
    let container_reach_sq = interaction_reach(game_mode).powi(2);
    let eye = [cur_x, cur_y + EYE_HEIGHT, cur_z];
    let container_within_reach = |pos: (DimensionId, i32, i32, i32)| {
        let (min, max) = block_box_bounds(pos.1, pos.2, pos.3);
        let closest = closest_point_on_box(eye, min, max);
        let dx = closest[0] - eye[0];
        let dy = closest[1] - eye[1];
        let dz = closest[2] - eye[2];
        dx * dx + dy * dy + dz * dz <= container_reach_sq
    };
    // When a container closes by distance below, clicks on the player's
    // own inventory section are translated to window 0 instead of being
    // dropped with the container slots.
    let mut effective_window = click.window_id.0;
    let mut effective_slot = click.slot;
    let mut furnace_handled = false;
    if is_furnace {
        if let Some(fpos) = (*open_furnace_pos)
            && fpos.0 == cur_dim
            && container_within_reach(fpos)
        {
            furnace_handled = true;
            let mut furnaces = state.furnaces.write();
            if let Some(f) = furnaces.get_mut_in(fpos.0, fpos.1, fpos.2, fpos.3) {
                let mut fslots = [
                    rad_core::packet::play::SimpleSlot {
                        count: f.input_count,
                        item_id: f.input_item,
                    },
                    rad_core::packet::play::SimpleSlot {
                        count: f.fuel_count,
                        item_id: f.fuel_item,
                    },
                    f.output_slot(),
                ];
                let furnace_result = {
                    let mut inv_guard = lock_or_recover(inventory);
                    let res = inv_guard.apply_furnace_click(
                        click.state_id.0,
                        click.slot,
                        click.button,
                        click.mode.0,
                        &mut fslots,
                    );
                    let pkt = encode_to_bytes(&inv_guard.to_furnace_container_set_content(
                        click.window_id.0,
                        fslots[0],
                        fslots[1],
                        fslots[2],
                    ));
                    (res, pkt)
                };
                if let Ok(modified) = furnace_result.0
                    && modified
                {
                    f.input_count = fslots[0].count;
                    f.input_item = fslots[0].item_id;
                    f.fuel_count = fslots[1].count;
                    f.fuel_item = fslots[1].item_id;
                    f.output_count = fslots[2].count;
                    f.output_item = fslots[2].item_id;
                    furnaces.mark_dirty();
                }
                if let Ok(bytes) = furnace_result.1 {
                    let _ = tx.try_send(bytes);
                }
            }
        } else {
            (*open_furnace_pos) = None;
            // Furnace player-inventory slots start at 3; translate them
            // to window 0 (slots 9..) and fall through to generic handling.
            if click.slot >= 3 {
                effective_window = 0;
                effective_slot = 9 + (click.slot - 3);
            }
        }
        if furnace_handled {
            sync_player_inventory(state, entity_id, inventory, tx).await;
            return;
        }
    }
    if (*open_chest_pos).is_some_and(|pos| pos.0 != cur_dim) {
        (*open_chest_pos) = None;
    }
    if (*open_chest_pos).is_some_and(|pos| !container_within_reach(pos)) {
        (*open_chest_pos) = None;
        if let Some(p) = state.players.write().get_mut(&entity_id) {
            p.open_chest = None;
        }
        // Chest-window player slots (27..63) map to window 0 slots 9...
        if click.window_id.0 > 0 && click.slot >= 27 {
            effective_window = 0;
            effective_slot = 9 + (click.slot - 27);
        }
    }
    let click_res = {
        let mut containers = if effective_window > 0 && !is_craft3x3 {
            Some(state.containers.write())
        } else {
            None
        };
        let res = {
            let chest_ref = containers.as_deref_mut().and_then(|c| {
                let pos = (*open_chest_pos)?;
                c.get_chest_and_components_mut_in(pos.0, pos.1, pos.2, pos.3)
                    .map(|(s, comp)| (s, Some(comp)))
            });
            lock_or_recover(inventory).apply_container_click_with_drop(
                effective_window,
                click.state_id.0,
                effective_slot,
                click.button,
                click.mode.0,
                chest_ref,
            )
        };
        match &res {
            Ok((chest_modified, _maybe_dropped)) => {
                if *chest_modified && let Some(ref mut c) = containers {
                    c.mark_dirty();
                }
                if is_craft3x3
                    && let Ok(bytes) = {
                        let inv_guard = lock_or_recover(inventory);
                        encode_to_bytes(
                            &inv_guard.to_crafting_container_set_content(click.window_id.0),
                        )
                    }
                {
                    let _ = tx.try_send(bytes);
                } else if let Some(ref mut c) = containers
                    && let Some(pos) = (*open_chest_pos)
                    && let Some((chest_slots, chest_comps)) =
                        c.get_chest_and_components_mut_in(pos.0, pos.1, pos.2, pos.3)
                {
                    if let Ok(bytes) = {
                        let inv_guard = lock_or_recover(inventory);
                        encode_to_bytes(&inv_guard.to_chest_container_set_content_stacks(
                            click.window_id.0,
                            chest_slots,
                            chest_comps,
                        ))
                    } {
                        let _ = tx.try_send(bytes);
                    }
                    if *chest_modified {
                        let other_viewers: Vec<_> = {
                            let players = state.players.read();
                            players
                                .iter()
                                .filter(|&(&eid, p)| eid != entity_id && p.open_chest == Some(pos))
                                .filter_map(|(_, p)| p.chest_sync_tx.clone())
                                .collect()
                        };
                        for sync_tx in other_viewers {
                            let _ = sync_tx.send(pos);
                        }
                    }
                }
            }
            Err(()) => {
                if is_craft3x3
                    && let Ok(bytes) = {
                        let inv_guard = lock_or_recover(inventory);
                        encode_to_bytes(
                            &inv_guard.to_crafting_container_set_content(click.window_id.0),
                        )
                    }
                {
                    let _ = tx.try_send(bytes);
                }
            }
        }
        // containers guard dropped here
        res
    };
    // Now handle the drop_stack part which requires await - but only if we had a valid click_res
    if let Ok((_, Some(mut drop_stack))) = click_res {
        let (pdim, px, py, pz, pyaw, ppitch) = {
            let players = state.players.read();
            players
                .get(&entity_id)
                .map_or((cur_dim, cur_x, cur_y, cur_z, 0.0f32, 0.0f32), |p| {
                    (p.dimension, p.x, p.y, p.z, p.yaw, p.pitch)
                })
        };
        let yaw_rad = f64::from(pyaw).to_radians();
        let pitch_rad = f64::from(ppitch).to_radians();
        let vx = -yaw_rad.sin() * pitch_rad.cos() * 0.3;
        let vy = -pitch_rad.sin() * 0.3 + 0.1;
        let vz = yaw_rad.cos() * pitch_rad.cos() * 0.3;
        if spawn_and_broadcast_dropped_item(
            state,
            pdim,
            [px, py + 1.32, pz],
            [vx, vy, vz],
            drop_stack.clone(),
            40,
        )
        .await
        .is_none()
        {
            lock_or_recover(inventory).insert_item_stack(&mut drop_stack);
        }
    }
    sync_player_inventory(state, entity_id, inventory, tx).await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_container_close(
    state: &Arc<ServerState>,
    entity_id: i32,
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
    tx: &OutboundSender,
    open_chest_pos: &mut Option<(DimensionId, i32, i32, i32)>,
    open_furnace_pos: &mut Option<(DimensionId, i32, i32, i32)>,
    open_merchant: &mut Option<super::merchant::MerchantSession>,
    close: ContainerClose,
) {
    if close.window_id.0 == crate::gameplay::inventory::MERCHANT_WINDOW_ID
        && open_merchant.is_some()
    {
        super::merchant::close_merchant(state, entity_id, inventory, tx, open_merchant).await;
        return;
    }
    if close.window_id.0 > 0 {
        if close.window_id.0 == crate::gameplay::inventory::CRAFTING_WINDOW_ID {
            lock_or_recover(inventory).close_craft3x3();
            sync_player_inventory(state, entity_id, inventory, tx).await;
        }
        *open_chest_pos = None;
        *open_furnace_pos = None;
        if let Some(p) = state.players.write().get_mut(&entity_id) {
            p.open_chest = None;
        }
    }
}
