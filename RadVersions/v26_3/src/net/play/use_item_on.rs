//! UseItemOn packet handler: block interactions, containers, redstone, and block placement.

use super::*;
use crate::world::worldgen::DimensionId;

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_use_item_on(
    state: &Arc<ServerState>,
    entity_id: i32,
    player_uuid: Uuid,
    username: &str,
    cur_x: f64,
    cur_y: f64,
    cur_z: f64,
    cur_yaw: f32,
    cur_pitch: f32,
    inventory: &Arc<std::sync::Mutex<PlayerInventory>>,
    tx: &OutboundSender,
    open_chest_pos: &mut Option<(DimensionId, i32, i32, i32)>,
    open_furnace_pos: &mut Option<(DimensionId, i32, i32, i32)>,
    use_on: UseItemOn,
) {
    // Invalid face (plan 6.2): drop the interaction entirely (ack only)
    // instead of silently targeting the clicked position itself.
    let Some(place_pos) = offset_block_pos(use_on.location, use_on.face.0) else {
        if let Ok(ack_bytes) = encode_to_bytes(&AcknowledgeBlockChange {
            sequence: use_on.sequence,
        }) {
            let _ = tx.try_send(ack_bytes);
        }
        return;
    };
    let cfg = &state.config;
    let (dead, mode, hp) = {
        let players = state.players.read();
        players
            .get(&entity_id)
            .map_or((true, cfg.game_mode, 0.0), |p| (p.dead, p.game_mode, p.hp))
    };
    // Dead/spectator actors must not interact at all (A8; `actor_inactive`
    // is `dead || mode == 3`, and a missing session above defaults to
    // dead, hence inactive). The guard is at handler top rather than only
    // on the redstone-wire branch: every other branch already required
    // `!dead && mode != 3` (placement also excludes adventure), leaving
    // only the redstone-wire and button branches unguarded, and every
    // exit path funnels to the same `AcknowledgeBlockChange` below, so
    // an ack-only early return preserves ack semantics for all paths
    // while also skipping any world access by inactive actors.
    if actor_inactive(dead, mode) {
        if let Ok(ack_bytes) = encode_to_bytes(&AcknowledgeBlockChange {
            sequence: use_on.sequence,
        }) {
            let _ = tx.try_send(ack_bytes);
        }
        return;
    }
    let cur_dim = state
        .players
        .read()
        .get(&entity_id)
        .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
            p.dimension
        });
    // Reach BEFORE any world access (A8 DoS): `get_block_in` below can
    // load/generate chunks under the world write lock, so an attacker
    // spamming far coordinates must be rejected on pure math first.
    // Mode-based eye-to-AABB reach plus not-behind look check and
    // world-bounds checks (plan 6.2) need only the packet coords and
    // the player's current eye/look/game-mode; see
    // `interaction_in_reach`. Both the clicked target and the derived
    // place target (a pure face offset of the clicked coords) are
    // checked here, so a click with neither in reach is ack-only
    // dropped without touching the world at all — mirroring the
    // fall-through-to-ack behaviour every branch previously relied on.
    let eye = [cur_x, cur_y + EYE_HEIGHT, cur_z];
    let look = look_direction(cur_yaw, cur_pitch);
    let (clicked_min, clicked_max) =
        block_box_bounds(use_on.location.x, use_on.location.y, use_on.location.z);
    let clicked_in_reach = interaction_in_reach(eye, look, clicked_min, clicked_max, mode)
        && use_on.location.x.abs() <= cfg.max_world_size
        && use_on.location.z.abs() <= cfg.max_world_size;
    let (place_min, place_max) = block_box_bounds(place_pos.x, place_pos.y, place_pos.z);
    let place_in_reach = interaction_in_reach(eye, look, place_min, place_max, mode)
        && place_pos.x.abs() <= cfg.max_world_size
        && place_pos.z.abs() <= cfg.max_world_size;
    if !clicked_in_reach && !place_in_reach {
        if let Ok(ack_bytes) = encode_to_bytes(&AcknowledgeBlockChange {
            sequence: use_on.sequence,
        }) {
            let _ = tx.try_send(ack_bytes);
        }
        return;
    }
    // Line-of-sight next: `interaction_los_blocked` takes only a world
    // *read* lock over cached chunks (no generation; see its docs) and
    // is consulted, via `&&` short-circuit, only for a target that
    // passed the pure reach check. The resulting booleans keep the
    // exact previous `within_reach`/`clicked_within_reach` semantics
    // (same operands, same order of evaluation per target).
    let clicked_within_reach = clicked_in_reach
        && !interaction_los_blocked(
            state,
            cur_dim,
            eye,
            clicked_min,
            clicked_max,
            Some((use_on.location.x, use_on.location.y, use_on.location.z)),
        );
    let within_reach = place_in_reach
        && !interaction_los_blocked(
            state,
            cur_dim,
            eye,
            place_min,
            place_max,
            Some((place_pos.x, place_pos.y, place_pos.z)),
        );
    let held = lock_or_recover(inventory).held_item();
    let player_box = Aabb::from_player(cur_x, cur_y, cur_z);

    // Only now — at least one target is in pure reach — touch the
    // world. (A place-only-in-reach click still reads the clicked
    // block, which is one face-step from the in-reach place target,
    // not an attacker-arbitrary far coordinate.)
    let clicked_state = {
        let mut world = state.world.write();
        world.get_block_in(
            cur_dim,
            use_on.location.x,
            use_on.location.y,
            use_on.location.z,
        )
    };

    let clicked_name = state
        .registries
        .block_by_state(clicked_state)
        .map(|b| b.name)
        .unwrap_or_default();
    let is_replaceable = |st: u16| -> bool {
        state.registries.is_air_state(st)
            || state.registries.is_fluid_state(st)
            || state.registries.block_by_state(st).is_some_and(|b| {
                matches!(
                    b.name.as_str(),
                    "minecraft:short_grass"
                        | "minecraft:tall_grass"
                        | "minecraft:fern"
                        | "minecraft:large_fern"
                        | "minecraft:dead_bush"
                        | "minecraft:seagrass"
                        | "minecraft:tall_seagrass"
                        | "minecraft:vine"
                        | "minecraft:glow_lichen"
                        | "minecraft:short_dry_grass"
                        | "minecraft:tall_dry_grass"
                        | "minecraft:leaf_litter"
                ) || (b.name == "minecraft:snow" && st == b.min_state)
            })
    };

    if !dead && mode != 3 && clicked_within_reach && clicked_name == "minecraft:crafting_table" {
        *open_chest_pos = None;
        *open_furnace_pos = None;
        let loaded_recipes = state.recipes.read().clone();
        {
            lock_or_recover(inventory).custom_recipes = loaded_recipes;
        }
        if let Some(p) = state.players.write().get_mut(&entity_id) {
            p.open_chest = None;
        }
        if let Ok(open_bytes) = encode_to_bytes(&OpenScreen {
            window_id: VarInt(crate::gameplay::inventory::CRAFTING_WINDOW_ID),
            window_type: VarInt(state.registries.menus.crafting),
            title: rad_core::nbt::NbtTag::String("Crafting".into()),
        }) {
            let _ = tx.try_send(open_bytes);
        }
        let craft_pkt = lock_or_recover(inventory)
            .to_crafting_container_set_content(crate::gameplay::inventory::CRAFTING_WINDOW_ID);
        if let Ok(content_bytes) = encode_to_bytes(&craft_pkt) {
            let _ = tx.try_send(content_bytes);
        }
    } else if !dead
        && mode != 3
        && clicked_within_reach
        && let Some((win_id, menu_name, title)) = match clicked_name.as_str() {
            "minecraft:anvil" | "minecraft:chipped_anvil" | "minecraft:damaged_anvil" => {
                Some((4, "minecraft:anvil", "Repair & Name"))
            }
            "minecraft:enchanting_table" => Some((5, "minecraft:enchantment", "Enchant")),
            "minecraft:brewing_stand" => Some((6, "minecraft:brewing_stand", "Brewing Stand")),
            "minecraft:stonecutter" => Some((7, "minecraft:stonecutter", "Stonecutter")),
            "minecraft:smithing_table" => Some((8, "minecraft:smithing", "Upgrade Gear")),
            _ => None,
        }
        && let Some(window_type) = state.registries.provider().menu_by_name(menu_name)
    {
        *open_chest_pos = None;
        *open_furnace_pos = None;
        if let Some(p) = state.players.write().get_mut(&entity_id) {
            p.open_chest = None;
        }
        if clicked_name == "minecraft:brewing_stand" {
            state.brewing_stands.write().ensure_stand(
                cur_dim,
                use_on.location.x,
                use_on.location.y,
                use_on.location.z,
            );
        }
        if let Ok(open_bytes) = encode_to_bytes(&OpenScreen {
            window_id: VarInt(win_id),
            window_type: VarInt(window_type),
            title: rad_core::nbt::NbtTag::String(title.into()),
        }) {
            let _ = tx.try_send(open_bytes);
        }
    } else if !dead
        && mode != 3
        && clicked_within_reach
        && (state.registries.blocks.lever.min_state..=state.registries.blocks.lever.max_state)
            .contains(&clicked_state)
    {
        let updates = {
            let mut world = state.world.write();
            state.world_sim.write().toggle_lever_in(
                &mut world,
                cur_dim,
                use_on.location.x,
                use_on.location.y,
                use_on.location.z,
            )
        };
        for (bx, by, bz, new_state) in updates {
            state
                .broadcast_in_dimension_except(
                    cur_dim,
                    &BlockUpdate {
                        pos: BlockPos::new(bx, by, bz),
                        block_state: VarInt(i32::from(new_state)),
                    },
                    None,
                )
                .await;
        }
    } else if clicked_within_reach
        && use_on.face.0 == 1
        && crate::world::sim::is_redstone_wire_with(clicked_state, &state.registries)
    {
        let toggled = {
            let mut world = state.world.write();
            state.world_sim.write().toggle_redstone_wire_dot_cross_in(
                &mut world,
                cur_dim,
                use_on.location.x,
                use_on.location.y,
                use_on.location.z,
            )
        };
        if let Some(new_state) = toggled {
            state
                .broadcast_in_dimension_except(
                    cur_dim,
                    &BlockUpdate {
                        pos: use_on.location,
                        block_state: VarInt(i32::from(new_state)),
                    },
                    None,
                )
                .await;
        }
    } else if !dead
        && mode != 3
        && clicked_within_reach
        && state
            .registries
            .block_by_state(clicked_state)
            .is_some_and(|b| b.name == "minecraft:comparator")
    {
        let updated = {
            let mut world = state.world.write();
            state.world_sim.write().comparator_toggle_mode_in(
                &mut world,
                cur_dim,
                use_on.location.x,
                use_on.location.y,
                use_on.location.z,
            )
        };
        if let Some(new_state) = updated {
            state
                .broadcast_in_dimension_except(
                    cur_dim,
                    &BlockUpdate {
                        pos: use_on.location,
                        block_state: VarInt(i32::from(new_state)),
                    },
                    None,
                )
                .await;
        }
    } else if !dead
        && mode != 3
        && clicked_within_reach
        && state
            .registries
            .block_by_state(clicked_state)
            .is_some_and(|b| b.name == "minecraft:repeater")
    {
        let updated = {
            let mut world = state.world.write();
            state.world_sim.write().repeater_cycle_delay_in(
                &mut world,
                cur_dim,
                use_on.location.x,
                use_on.location.y,
                use_on.location.z,
            )
        };
        if let Some(new_state) = updated {
            state
                .broadcast_in_dimension_except(
                    cur_dim,
                    &BlockUpdate {
                        pos: use_on.location,
                        block_state: VarInt(i32::from(new_state)),
                    },
                    None,
                )
                .await;
        }
    } else if clicked_within_reach
        && state
            .registries
            .block_by_state(clicked_state)
            .is_some_and(|b| b.name.ends_with("_button"))
    {
        let cur_tick = state.tick_count.load(std::sync::atomic::Ordering::Relaxed);
        let updates = {
            let mut world = state.world.write();
            state.world_sim.write().press_button_in(
                &mut world,
                cur_dim,
                use_on.location.x,
                use_on.location.y,
                use_on.location.z,
                cur_tick,
            )
        };
        for (bx, by, bz, new_state) in updates {
            state
                .broadcast_in_dimension_except(
                    cur_dim,
                    &BlockUpdate {
                        pos: BlockPos::new(bx, by, bz),
                        block_state: VarInt(i32::from(new_state)),
                    },
                    None,
                )
                .await;
        }
    } else if !dead
        && mode != 3
        && clicked_within_reach
        && state
            .registries
            .block_by_state(clicked_state)
            .is_some_and(|b| {
                (b.name.ends_with("_door") && b.name != "minecraft:iron_door")
                    || (b.name.ends_with("_trapdoor") && b.name != "minecraft:iron_trapdoor")
                    || b.name.ends_with("_fence_gate")
            })
    {
        let updates = {
            let mut world = state.world.write();
            state.world_sim.write().toggle_openable_in(
                &mut world,
                cur_dim,
                use_on.location.x,
                use_on.location.y,
                use_on.location.z,
            )
        };
        for (bx, by, bz, new_state) in updates {
            state
                .broadcast_in_dimension_except(
                    cur_dim,
                    &BlockUpdate {
                        pos: BlockPos::new(bx, by, bz),
                        block_state: VarInt(i32::from(new_state)),
                    },
                    None,
                )
                .await;
        }
    } else if !dead && mode != 3 && clicked_within_reach && clicked_name == "minecraft:tnt" {
        let updates = {
            let mut world = state.world.write();
            crate::world::sim::WorldSim::detonate_tnt_in(
                &mut world,
                cur_dim,
                use_on.location.x,
                use_on.location.y,
                use_on.location.z,
                3,
            )
        };
        for (bx, by, bz, new_state) in updates {
            state
                .broadcast_in_dimension_except(
                    cur_dim,
                    &BlockUpdate {
                        pos: BlockPos::new(bx, by, bz),
                        block_state: VarInt(i32::from(new_state)),
                    },
                    None,
                )
                .await;
        }
    } else if !dead && mode != 3 && clicked_within_reach && clicked_name.ends_with("_bed") {
        use crate::gameplay::player_lifecycle::{
            BedUseOutcome, is_night_or_thunder, monsters_nearby,
        };
        let bed_pos = (
            f64::from(use_on.location.x) + 0.5,
            f64::from(use_on.location.y) + 0.5625,
            f64::from(use_on.location.z) + 0.5,
        );
        let mob_positions: Vec<(f64, f64, f64, bool)> = {
            let entities = state.entities.read();
            entities
                .all_mobs()
                .filter(|m| m.dimension == cur_dim)
                .map(|m| (m.x, m.y, m.z, m.kind.is_hostile()))
                .collect()
        };
        let nearby_monsters = monsters_nearby(bed_pos, &mob_positions, 8.0);
        let night = is_night_or_thunder(state.level_meta.read().day_time, false);
        let outcome =
            state
                .sleeping
                .write()
                .try_sleep(player_uuid, cur_dim, night, nearby_monsters, bed_pos);
        match outcome {
            BedUseOutcome::SleepAndSetSpawn => {
                state.bed_spawns.write().insert(player_uuid, bed_pos);
                send_chat_to(tx, "Respawn point set".into());
                state.apply_advancement_event(
                    player_uuid,
                    &crate::gameplay::advancements::AdvancementEvent::Slept,
                );
            }
            BedUseOutcome::NoSleepDaytime => {
                send_chat_to(tx, "You can only sleep at night".into());
            }
            BedUseOutcome::NotSafeMonstersNearby => {
                send_chat_to(tx, "You may not rest now; there are monsters nearby".into());
            }
            BedUseOutcome::TooTired => {
                send_chat_to(tx, "You are too tired to sleep right now".into());
            }
            BedUseOutcome::ExplodePower5 => {
                send_chat_to(tx, "You can not rest in this dimension".into());
                apply_player_damage(state, entity_id, 5.0, cur_yaw, None).await;
            }
        }
        let _ = hp;
    } else if !dead
        && mode != 3
        && clicked_within_reach
        && let Some(clicked_kind) = crate::world::sim::FurnaceKind::from_block_name(&clicked_name)
    {
        *open_chest_pos = None;
        let fpos = (
            cur_dim,
            use_on.location.x,
            use_on.location.y,
            use_on.location.z,
        );
        *open_furnace_pos = Some(fpos);
        let fsnap = {
            let mut furnaces = state.furnaces.write();
            let ent = furnaces.ensure_get_mut_in(fpos.0, fpos.1, fpos.2, fpos.3);
            ent.kind = clicked_kind;
            ent.clone()
        };
        let mut batch = BytesMut::with_capacity(512);
        let wid = VarInt(crate::gameplay::inventory::FURNACE_WINDOW_ID);
        let window_type = match clicked_kind {
            crate::world::sim::FurnaceKind::Furnace => state.registries.menus.furnace,
            crate::world::sim::FurnaceKind::BlastFurnace => state.registries.menus.blast_furnace,
            crate::world::sim::FurnaceKind::Smoker => state.registries.menus.smoker,
        };
        let _ = encode_packet(
            &OpenScreen {
                window_id: wid,
                window_type: VarInt(window_type),
                title: rad_core::nbt::NbtTag::String(clicked_kind.title().into()),
            },
            &mut batch,
        );
        let _ = encode_packet(
            &lock_or_recover(inventory).to_furnace_container_set_content(
                crate::gameplay::inventory::FURNACE_WINDOW_ID,
                rad_core::packet::play::SimpleSlot {
                    count: fsnap.input_count,
                    item_id: fsnap.input_item,
                },
                rad_core::packet::play::SimpleSlot {
                    count: fsnap.fuel_count,
                    item_id: fsnap.fuel_item,
                },
                fsnap.output_slot(),
            ),
            &mut batch,
        );
        let _ = encode_packet(
            &rad_core::packet::play::ContainerSetData {
                window_id: wid,
                property: 0,
                value: fsnap.burn_time as i16,
            },
            &mut batch,
        );
        let _ = encode_packet(
            &rad_core::packet::play::ContainerSetData {
                window_id: wid,
                property: 1,
                value: 300,
            },
            &mut batch,
        );
        let _ = encode_packet(
            &rad_core::packet::play::ContainerSetData {
                window_id: wid,
                property: 2,
                value: fsnap.cook_progress as i16,
            },
            &mut batch,
        );
        let _ = encode_packet(
            &rad_core::packet::play::ContainerSetData {
                window_id: wid,
                property: 3,
                value: fsnap.kind.cook_ticks() as i16,
            },
            &mut batch,
        );
        let _ = tx.try_send(batch.freeze());
    } else if !dead && mode != 3 && clicked_within_reach && clicked_name == "minecraft:chest" {
        *open_furnace_pos = None;
        let cpos = (
            cur_dim,
            use_on.location.x,
            use_on.location.y,
            use_on.location.z,
        );
        let chest_data = {
            let mut containers = state.containers.write();
            let is_new_chest = containers
                .get_chest_mut_in(cpos.0, cpos.1, cpos.2, cpos.3)
                .is_none();
            containers.ensure_chest_in(cpos.0, cpos.1, cpos.2, cpos.3);
            if is_new_chest {
                let loot = crate::world::worldgen::structure_chest_loot_with(
                    state.config.world_seed,
                    cpos.1,
                    cpos.2,
                    cpos.3,
                    state.registries.provider().as_ref(),
                );
                if let Some(slots) = containers.get_chest_mut_in(cpos.0, cpos.1, cpos.2, cpos.3) {
                    *slots = loot;
                }
            }
            let slots = containers
                .get_chest_mut_in(cpos.0, cpos.1, cpos.2, cpos.3)
                .cloned();
            let comps = containers
                .get_chest_components_in(cpos.0, cpos.1, cpos.2, cpos.3)
                .map(<[rad_core::packet::play::ItemComponentPatch]>::to_vec)
                .unwrap_or_default();
            slots.map(|s| (s, comps))
        };
        if let Some((slots, comps)) = chest_data {
            *open_chest_pos = Some(cpos);
            if let Some(p) = state.players.write().get_mut(&entity_id) {
                p.open_chest = Some(cpos);
            }
            if let Ok(open_bytes) = encode_to_bytes(&OpenScreen {
                window_id: VarInt(1),
                window_type: VarInt(2),
                title: rad_core::nbt::NbtTag::String("Chest".into()),
            }) {
                let _ = tx.try_send(open_bytes);
            }
            if let Ok(content_bytes) = {
                let inv_guard = lock_or_recover(inventory);
                encode_to_bytes(&inv_guard.to_chest_container_set_content_stacks(1, &slots, &comps))
            } {
                let _ = tx.try_send(content_bytes);
            }
        }
    } else if !dead
        && mode != 2
        && mode != 3
        && clicked_within_reach
        && held.count > 0
        && clicked_name == "minecraft:end_portal_frame"
        && state.registries.item_name_by_id(held.item_id) == Some("minecraft:ender_eye")
    {
        if let Some(frame_def) = state.registries.block_by_name("minecraft:end_portal_frame")
            && clicked_state >= frame_def.min_state.saturating_add(4)
        {
            let eyed_state = clicked_state - 4;
            let mut updates = Vec::new();
            {
                let mut world = state.world.write();
                if world.set_block_in(
                    cur_dim,
                    use_on.location.x,
                    use_on.location.y,
                    use_on.location.z,
                    eyed_state,
                ) {
                    updates.push((
                        use_on.location.x,
                        use_on.location.y,
                        use_on.location.z,
                        eyed_state,
                    ));
                    updates.extend(crate::world::portals::try_activate_end_portal(
                        &mut world,
                        cur_dim,
                        use_on.location.x,
                        use_on.location.y,
                        use_on.location.z,
                    ));
                }
            }
            if !updates.is_empty() {
                if mode != 1 && lock_or_recover(inventory).consume_held_item() {
                    sync_player_inventory(state, entity_id, inventory, tx).await;
                }
                for (bx, by, bz, st) in updates {
                    state
                        .broadcast_in_dimension_except(
                            cur_dim,
                            &BlockUpdate {
                                pos: BlockPos::new(bx, by, bz),
                                block_state: VarInt(i32::from(st)),
                            },
                            None,
                        )
                        .await;
                }
            }
        }
    } else if !dead
        && mode != 2
        && mode != 3
        && within_reach
        && held.count > 0
        && state.registries.item_name_by_id(held.item_id) == Some("minecraft:bone_meal")
        && matches!(
            clicked_name.as_str(),
            "minecraft:wheat" | "minecraft:carrots" | "minecraft:potatoes" | "minecraft:beetroots"
        )
        && let Some(block_entry) = state.registries.block_by_state(clicked_state)
        && let Some(next_state) =
            bonemeal_crop_next_state(clicked_state, block_entry.min_state, block_entry.max_state)
    {
        let set_ok = state.world.write().set_block_in(
            cur_dim,
            use_on.location.x,
            use_on.location.y,
            use_on.location.z,
            next_state,
        );
        if set_ok {
            if mode != 1 && lock_or_recover(inventory).consume_held_item() {
                sync_player_inventory(state, entity_id, inventory, tx).await;
            }
            state
                .broadcast_in_dimension_except(
                    cur_dim,
                    &BlockUpdate {
                        pos: use_on.location,
                        block_state: VarInt(i32::from(next_state)),
                    },
                    None,
                )
                .await;
        }
    } else if !dead
        && mode != 2
        && mode != 3
        && within_reach
        && held.count > 0
        && matches!(
            state.registries.item_name_by_id(held.item_id),
            Some("minecraft:flint_and_steel" | "minecraft:fire_charge")
        )
    {
        let is_fire_charge =
            state.registries.item_name_by_id(held.item_id) == Some("minecraft:fire_charge");
        let mut updates = {
            let mut world = state.world.write();
            let portal_updates = crate::world::portals::try_light_nether_portal(
                &mut world,
                cur_dim,
                place_pos.x,
                place_pos.y,
                place_pos.z,
            );
            if !portal_updates.is_empty() {
                portal_updates
            } else {
                let target_state =
                    world.get_block_in(cur_dim, place_pos.x, place_pos.y, place_pos.z);
                if state.registries.is_air_state(target_state)
                    && world.set_block_in(
                        cur_dim,
                        place_pos.x,
                        place_pos.y,
                        place_pos.z,
                        state.registries.blocks.fire.default_state,
                    )
                {
                    let cur_tick = state.tick_count.load(Ordering::Relaxed);
                    state.world_sim.write().on_block_changed_in(
                        &mut world,
                        cur_dim,
                        place_pos.x,
                        place_pos.y,
                        place_pos.z,
                        cur_tick,
                    );
                    vec![(
                        place_pos.x,
                        place_pos.y,
                        place_pos.z,
                        state.registries.blocks.fire.default_state,
                    )]
                } else {
                    Vec::new()
                }
            }
        };
        if !updates.is_empty() {
            if is_fire_charge && mode != 1 && lock_or_recover(inventory).consume_held_item() {
                sync_player_inventory(state, entity_id, inventory, tx).await;
            }
            for (bx, by, bz, st) in updates.drain(..) {
                state
                    .broadcast_in_dimension_except(
                        cur_dim,
                        &BlockUpdate {
                            pos: BlockPos::new(bx, by, bz),
                            block_state: VarInt(i32::from(st)),
                        },
                        None,
                    )
                    .await;
            }
        }
    } else if !dead
        && mode != 2
        && mode != 3
        && within_reach
        && held.count > 0
        && let Some(raw_block_state) =
            crate::gameplay::inventory::item_id_to_block_state_with(held.item_id, &state.registries)
    {
        let replacing_clicked = !state.registries.is_air_state(clicked_state)
            && !state.registries.is_fluid_state(clicked_state)
            && is_replaceable(clicked_state);
        let place_pos = if replacing_clicked {
            use_on.location
        } else {
            place_pos
        };
        let mut block_state = crate::world::sim::orient_block_on_place_with(
            raw_block_state,
            cur_yaw,
            cur_pitch,
            use_on.face.0,
            use_on.cursor_y,
            &state.registries,
        );
        // Doors: hinge goes on the side with the supporting block, like vanilla.
        if state
            .registries
            .block_by_state(block_state)
            .is_some_and(|b| b.name.ends_with("_door"))
            && let Some(hinge) = {
                let mut world = state.world.write();
                crate::world::sim::door_hinge_at(
                    &mut world,
                    cur_dim,
                    (place_pos.x, place_pos.y, place_pos.z),
                    block_state,
                    &state.registries,
                )
            }
            && let Some(with_hinge) = state
                .registries
                .state_with_properties(block_state, &[("hinge", hinge)])
        {
            block_state = with_hinge;
        }
        // Leaves placed by a player are persistent, like vanilla.
        if state
            .registries
            .block_by_state(block_state)
            .is_some_and(|b| b.name.ends_with("_leaves"))
            && let Some(persistent) = state
                .registries
                .state_with_properties(block_state, &[("persistent", "true")])
        {
            block_state = persistent;
        }
        // Chests: connect to an adjacent single chest with the same facing.
        if state
            .registries
            .block_by_state(block_state)
            .is_some_and(|b| b.name == "minecraft:chest" || b.name == "minecraft:trapped_chest")
            && let Some(kind) = {
                let mut world = state.world.write();
                crate::world::sim::chest_type_for_placement(
                    &mut world,
                    cur_dim,
                    place_pos.x,
                    place_pos.y,
                    place_pos.z,
                    block_state,
                    &state.registries,
                )
            }
            && let Some(with_type) = state
                .registries
                .state_with_properties(block_state, &[("type", kind)])
        {
            block_state = with_type;
        }
        // Merge matching single slab into double slab when clicking its inner face
        let mut final_place_pos = place_pos;
        if let (Some(placed_def), Some(clicked_def)) = (
            state.registries.block_by_state(block_state),
            state.registries.block_by_state(clicked_state),
        ) && placed_def.name.ends_with("_slab")
            && placed_def.name == clicked_def.name
            && clicked_def.max_state - clicked_def.min_state == 5
        {
            let clicked_rel = clicked_state - clicked_def.min_state;
            let clicked_type = state.registries.state_property(clicked_state, "type");
            let is_top = clicked_type.map_or(clicked_rel < 2, |t| t == "top");
            let is_bottom = clicked_type.map_or((2..4).contains(&clicked_rel), |t| t == "bottom");
            if (is_bottom && use_on.face.0 == 1) || (is_top && use_on.face.0 == 0) {
                block_state = state
                    .registries
                    .state_with_properties(
                        clicked_state,
                        &[("type", "double"), ("waterlogged", "false")],
                    )
                    .unwrap_or(clicked_def.min_state + 5); // double, waterlogged=false
                final_place_pos = use_on.location;
            }
        }
        let place_pos = final_place_pos;
        let overlaps_player = player_box.max_x > f64::from(place_pos.x)
            && player_box.min_x < f64::from(place_pos.x + 1)
            && player_box.max_y > f64::from(place_pos.y)
            && player_box.min_y < f64::from(place_pos.y + 1)
            && player_box.max_z > f64::from(place_pos.z)
            && player_box.min_z < f64::from(place_pos.z + 1);
        let is_solid_place = crate::world::physics::block_collision_boxes_with(
            block_state,
            state.registries.provider().as_ref(),
        )
        .is_some_and(|boxes| !boxes.is_empty());
        let target_state =
            state
                .world
                .write()
                .get_block_in(cur_dim, place_pos.x, place_pos.y, place_pos.z);
        let target_is_water_source = is_water_source(target_state, &state.registries);
        if target_is_water_source
            && let Some(waterlogged) = state
                .registries
                .state_with_properties(block_state, &[("waterlogged", "true")])
        {
            block_state = waterlogged;
        }
        let merging_double_slab = state
            .registries
            .block_by_state(block_state)
            .is_some_and(|b| b.name.ends_with("_slab") && block_state - b.min_state >= 4);
        let target_replaceable = merging_double_slab || is_replaceable(target_state);
        let is_door_place = state
            .registries
            .block_by_state(block_state)
            .is_some_and(|b| b.name.ends_with("_door"));
        let door_space_ok = if is_door_place {
            let up_state = state.world.write().get_block_in(
                cur_dim,
                place_pos.x,
                place_pos.y + 1,
                place_pos.z,
            );
            is_replaceable(up_state)
        } else {
            true
        };
        let has_support =
            if crate::world::sim::is_redstone_wire_with(block_state, &state.registries)
                || crate::world::sim::floor_dependent_item_with(block_state, &state.registries)
                    .is_some()
            {
                place_pos.y > crate::world::anvil::MIN_WORLD_Y
                    && crate::world::sim::supports_redstone_with(
                        state.world.write().get_block_in(
                            cur_dim,
                            place_pos.x,
                            place_pos.y - 1,
                            place_pos.z,
                        ),
                        &state.registries,
                    )
            } else {
                true
            };
        if !target_replaceable
            || !has_support
            || !door_space_ok
            || (is_solid_place && overlaps_player)
        {
            if let Ok(bytes) = encode_to_bytes(&BlockUpdate {
                pos: place_pos,
                block_state: VarInt(i32::from(target_state)),
            }) {
                let _ = tx.try_send(bytes);
            }
        } else {
            let p_ctx = ServerPlayerContext {
                entity_id,
                username: username.to_owned(),
                x: cur_x,
                y: cur_y,
                z: cur_z,
                hp,
            };
            let (res, actions) = state.radons.read().dispatch_block_place(
                &p_ctx,
                place_pos.x,
                place_pos.y,
                place_pos.z,
                block_state,
            );
            state.execute_radon_actions(actions).await;

            if res == ServerEventResult::Allow {
                let cur_dim = state
                    .players
                    .read()
                    .get(&entity_id)
                    .map_or(crate::world::worldgen::DimensionId::Overworld, |p| {
                        p.dimension
                    });
                if is_spawn_protected(cfg, cur_dim, place_pos)
                    && state.permission_level(username, Some(player_uuid)).await < 1
                {
                    let prev = state.world.write().get_block_in(
                        cur_dim,
                        place_pos.x,
                        place_pos.y,
                        place_pos.z,
                    );
                    if let Ok(bytes) = encode_to_bytes(&BlockUpdate {
                        pos: place_pos,
                        block_state: VarInt(i32::from(prev)),
                    }) {
                        let _ = tx.try_send(bytes);
                    }
                    let _ = tx.try_send(
                        encode_to_bytes(&AcknowledgeBlockChange {
                            sequence: use_on.sequence,
                        })
                        .unwrap_or_default(),
                    );
                    return;
                }
                let changed = {
                    let mut world = state.world.write();
                    let ok = world.set_block_in(
                        cur_dim,
                        place_pos.x,
                        place_pos.y,
                        place_pos.z,
                        block_state,
                    );
                    if ok {
                        let cur_tick = state.tick_count.load(Ordering::Relaxed);
                        state.world_sim.write().on_block_changed_in(
                            &mut world,
                            cur_dim,
                            place_pos.x,
                            place_pos.y,
                            place_pos.z,
                            cur_tick,
                        );
                    }
                    ok
                };
                if changed {
                    if state
                        .registries
                        .block_by_state(block_state)
                        .is_some_and(|b| b.name.ends_with("_door"))
                    {
                        let upper_state = state
                            .registries
                            .state_with_properties(block_state, &[("half", "upper")])
                            .unwrap_or(block_state.saturating_sub(8));
                        let upper_y = place_pos.y + 1;
                        let upper_placed = {
                            let mut world = state.world.write();
                            let cur_up =
                                world.get_block_in(cur_dim, place_pos.x, upper_y, place_pos.z);
                            if is_replaceable(cur_up) {
                                let ok = world.set_block_in(
                                    cur_dim,
                                    place_pos.x,
                                    upper_y,
                                    place_pos.z,
                                    upper_state,
                                );
                                if ok {
                                    let cur_tick = state.tick_count.load(Ordering::Relaxed);
                                    state.world_sim.write().on_block_changed_in(
                                        &mut world,
                                        cur_dim,
                                        place_pos.x,
                                        upper_y,
                                        place_pos.z,
                                        cur_tick,
                                    );
                                }
                                ok
                            } else {
                                false
                            }
                        };
                        if upper_placed {
                            state
                                .broadcast_in_dimension_except(
                                    cur_dim,
                                    &BlockUpdate {
                                        pos: BlockPos::new(place_pos.x, upper_y, place_pos.z),
                                        block_state: VarInt(i32::from(upper_state)),
                                    },
                                    None,
                                )
                                .await;
                        }
                    }
                    state
                        .player_stats
                        .write()
                        .entry(player_uuid)
                        .or_default()
                        .blocks_placed += 1;
                    let placed_name = state.registries.block_by_state(block_state).map(|b| b.name);
                    if let Some(name) = placed_name.clone() {
                        state.apply_advancement_event(
                            player_uuid,
                            &crate::gameplay::advancements::AdvancementEvent::BlockPlaced(name),
                        );
                    }
                    // Wither spawn: last skull completing soul-sand T.
                    if placed_name.as_deref().is_some_and(|n| {
                        n.contains("wither_skeleton_skull")
                            || n.contains("wither_skeleton_wall_skull")
                    }) {
                        let formed = {
                            // Snapshot the 6 structure cells first
                            // (get_block_in needs &mut world).
                            let cells: [(i32, i32, Option<String>); 6] = {
                                let mut world = state.world.write();
                                let mut snap: [(i32, i32, Option<String>); 6] =
                                    std::array::from_fn(|_| (0, 0, None));
                                let positions = [
                                    (place_pos.x, place_pos.y - 3),
                                    (place_pos.x, place_pos.y - 2),
                                    (place_pos.x, place_pos.y - 1),
                                    (place_pos.x - 1, place_pos.y),
                                    (place_pos.x, place_pos.y),
                                    (place_pos.x + 1, place_pos.y),
                                ];
                                for (slot, &(bx, by)) in snap.iter_mut().zip(positions.iter()) {
                                    let sid = world.get_block_in(cur_dim, bx, by, place_pos.z);
                                    *slot = (
                                        bx,
                                        by,
                                        state
                                            .registries
                                            .block_by_state(sid)
                                            .map(|b| b.name.clone()),
                                    );
                                }
                                snap
                            };
                            crate::gameplay::vehicles_bosses::is_wither_spawn_structure(
                                |bx, by, _bz| {
                                    cells
                                        .iter()
                                        .find(|(cx, cy, _)| *cx == bx && *cy == by)
                                        .and_then(|(_, _, name)| name.clone())
                                },
                                place_pos.x,
                                place_pos.y - 2,
                                place_pos.z,
                            )
                        };
                        if formed {
                            let eid = state.next_entity_id.fetch_add(1, Ordering::Relaxed);
                            let boss = crate::gameplay::vehicles_bosses::BossState::spawn_at(
                                crate::gameplay::vehicles_bosses::BossKind::Wither,
                                cur_dim,
                                f64::from(place_pos.x) + 0.5,
                                f64::from(place_pos.y) + 1.0,
                                f64::from(place_pos.z) + 0.5,
                            );
                            state.bosses.write().insert(eid, boss);
                            if let Some(type_id) = state
                                .registries
                                .provider()
                                .entity_by_name("minecraft:wither")
                            {
                                let pkt = rad_core::packet::play::SpawnEntity {
                                    entity_id: VarInt(eid),
                                    uuid: Uuid::new_v3(&Uuid::NAMESPACE_OID, &eid.to_be_bytes()),
                                    entity_type: VarInt(type_id),
                                    x: f64::from(place_pos.x) + 0.5,
                                    y: f64::from(place_pos.y) + 1.0,
                                    z: f64::from(place_pos.z) + 0.5,
                                    velocity: rad_core::types::LpVec3::ZERO,
                                    pitch: 0,
                                    yaw: 0,
                                    head_yaw: 0,
                                    data: VarInt(0),
                                };
                                state
                                    .broadcast_in_dimension_except(cur_dim, &pkt, None)
                                    .await;
                            }
                            state
                                .broadcast_chat("The Wither is spawning...".to_owned())
                                .await;
                        }
                    }
                    if let Some(kind) = placed_name
                        .as_deref()
                        .and_then(crate::world::sim::FurnaceKind::from_block_name)
                    {
                        state.furnaces.write().insert_in(
                            cur_dim,
                            place_pos.x,
                            place_pos.y,
                            place_pos.z,
                            crate::world::sim::FurnaceEntity {
                                kind,
                                ..Default::default()
                            },
                        );
                    }
                    if placed_name.as_deref() == Some("minecraft:chest") {
                        state.containers.write().ensure_chest_in(
                            cur_dim,
                            place_pos.x,
                            place_pos.y,
                            place_pos.z,
                        );
                    }
                    if mode == 0 && lock_or_recover(inventory).consume_held_item() {
                        sync_player_inventory(state, entity_id, inventory, tx).await;
                    }
                    state
                        .broadcast_in_dimension_except(
                            cur_dim,
                            &BlockUpdate {
                                pos: place_pos,
                                block_state: VarInt(i32::from(block_state)),
                            },
                            None,
                        )
                        .await;
                    let rs_updates = {
                        let mut world = state.world.write();
                        state.world_sim.write().update_redstone_around_in(
                            &mut world,
                            cur_dim,
                            place_pos.x,
                            place_pos.y,
                            place_pos.z,
                        )
                    };
                    for (ux, uy, uz, ustate) in rs_updates {
                        state
                            .broadcast_in_dimension_except(
                                cur_dim,
                                &BlockUpdate {
                                    pos: BlockPos {
                                        x: ux,
                                        y: uy,
                                        z: uz,
                                    },
                                    block_state: VarInt(i32::from(ustate)),
                                },
                                None,
                            )
                            .await;
                    }
                }
            }
        }
    }
    if let Ok(ack_bytes) = encode_to_bytes(&AcknowledgeBlockChange {
        sequence: use_on.sequence,
    }) {
        let _ = tx.try_send(ack_bytes);
    }
}

/// Advances a crop block state by 2 growth stages on bonemeal, clamping at `max_state`.
const fn bonemeal_crop_next_state(
    current_state: u16,
    min_state: u16,
    max_state: u16,
) -> Option<u16> {
    if current_state < min_state || current_state >= max_state {
        return None;
    }
    let next = current_state.saturating_add(2);
    Some(if next > max_state { max_state } else { next })
}

/// Returns `true` when `state` is a water source block (`level=0`), which is
/// the only case that may turn a placed block waterlogged.
fn is_water_source(state: u16, registries: &crate::registries::Version26_3Registries) -> bool {
    registries
        .block_by_state(state)
        .is_some_and(|block| block.name == "minecraft:water")
        && registries
            .state_property(state, "level")
            .map_or(state == registries.blocks.water.min_state, |level| {
                level == "0"
            })
}

#[cfg(test)]
mod tests {
    use super::{
        BlockPos, bonemeal_crop_next_state, handle_use_item_on, is_water_source, offset_block_pos,
    };
    use crate::config::{ServerConfig, ServerForwardingMode};
    use crate::gameplay::inventory::PlayerInventory;
    use crate::net::{
        ChunkBatchState, MAX_PLAYER_OUTBOUND_BYTES, PlayerSession, ServerState, outbound_channel,
    };
    use crate::registries::{Version26_3Registries, synthetic_26_3_test_provider};
    use crate::world::worldgen::DimensionId;
    use rad_core::codec::DEFAULT_MAX_PACKET_SIZE;
    use rad_core::packet::play::{AcknowledgeBlockChange, UseItemOn};
    use rad_core::types::VarInt;
    use std::sync::Arc;
    use std::time::Duration;
    use uuid::Uuid;

    #[test]
    fn bonemeal_advances_crop_growth_and_clamps_at_max_stage() {
        assert_eq!(bonemeal_crop_next_state(100, 100, 107), Some(102));
        assert_eq!(bonemeal_crop_next_state(106, 100, 107), Some(107));
        assert_eq!(bonemeal_crop_next_state(107, 100, 107), None);
    }

    #[test]
    fn invalid_face_offsets_to_none_so_interaction_is_dropped() {
        // Plan 6.2: face must be 0..=5; anything else is rejected rather
        // than silently targeting the clicked position.
        let pos = BlockPos::new(1, 64, 2);
        assert_eq!(offset_block_pos(pos, 0), Some(BlockPos::new(1, 63, 2)));
        assert_eq!(offset_block_pos(pos, 1), Some(BlockPos::new(1, 65, 2)));
        assert_eq!(offset_block_pos(pos, 2), Some(BlockPos::new(1, 64, 1)));
        assert_eq!(offset_block_pos(pos, 3), Some(BlockPos::new(1, 64, 3)));
        assert_eq!(offset_block_pos(pos, 4), Some(BlockPos::new(0, 64, 2)));
        assert_eq!(offset_block_pos(pos, 5), Some(BlockPos::new(2, 64, 2)));
        assert_eq!(offset_block_pos(pos, 6), None);
        assert_eq!(offset_block_pos(pos, -1), None);
        assert_eq!(offset_block_pos(pos, i32::MAX), None);
    }

    #[test]
    fn only_water_sources_allow_waterlogging() {
        let regs =
            Version26_3Registries::from_provider(Arc::new(synthetic_26_3_test_provider()), true)
                .expect("synthetic registries");
        let water_min = regs.blocks.water.min_state;
        assert!(is_water_source(water_min, &regs));
        assert!(!is_water_source(water_min + 1, &regs));
        assert!(!is_water_source(regs.blocks.air.default_state, &regs));
    }

    /// Builds a fresh empty-world state (no chunks loaded) with one
    /// session at (0.5, 64, 0.5), runs one top-face UseItemOn click at
    /// `location` through the real handler, and returns the state plus
    /// the first outbound frame. Mirrors the `packet_cache_test_state`
    /// construction in `play_helpers` tests.
    async fn run_use_item_on_click(
        dead: bool,
        game_mode: u8,
        location: BlockPos,
    ) -> (Arc<ServerState>, bytes::Bytes) {
        let cfg = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            allow_direct_lan: true,
            forwarding_mode: ServerForwardingMode::None,
            forwarding_secret: b"server-test-secret".to_vec(),
            motd: "RadServer Test".into(),
            favicon: None,
            max_players: 50,
            view_distance: 2,
            simulation_distance: 2,
            tps: 20,
            game_mode: 0,
            spawn_x: 0.5,
            spawn_y: 64.0,
            spawn_z: 0.5,
            brand: "RadServer".into(),
            lobby_server: None,
            max_packet_size: DEFAULT_MAX_PACKET_SIZE,
            compression_threshold: -1,
            max_global_outbound_bytes: 256 * 1024 * 1024,
            max_concurrent_logins: 64,
            login_timeout_secs: 10,
            forwarding_timeout_secs: 5,
            configuration_timeout_secs: 10,
            play_read_timeout_secs: 35,
            admins: std::collections::HashSet::new(),
            max_mobs: 256,
            autosave_interval_secs: 300,
            world_type: "flat".into(),
            world_seed: 0,
            level_name: "world".into(),
            difficulty: 1,
            pvp: true,
            simulation_profile: crate::config::SimulationProfile::Balanced,
            force_gamemode: false,
            white_list: None,
            enforce_whitelist: false,
            metrics_bind_addr: None,
            op_permission_level: 4,
            spawn_protection: 0,
            enable_status: true,
            hide_online_players: false,
            hardcore: false,
            player_idle_timeout: 0,
            max_world_size: 29_999_984,
            allow_native_radons: false,
            trusted_radon_keys: Vec::new(),
            tcp_fast_open: false,
            metrics_token: None,
        };
        let pkg = Arc::new(
            rad_core::version_package::LoadedVersionPackage::minimal_synthetic_for_tests(&[
                ("minecraft:air", 0),
                ("minecraft:stone", 1),
                ("minecraft:diamond", 2),
                ("minecraft:diamond_sword", 3),
            ]),
        );
        let registries = Arc::new(
            Version26_3Registries::from_provider(Arc::new(synthetic_26_3_test_provider()), true)
                .expect("synthetic 26.3 registries"),
        );
        let state = Arc::new(ServerState::new_with_world_dir_and_registries(
            cfg, None, pkg, registries,
        ));
        let (tx, mut rx, _cancel) = outbound_channel(16, MAX_PLAYER_OUTBOUND_BYTES);
        state.players.write().insert(
            1,
            PlayerSession {
                entity_id: 1,
                uuid: Uuid::from_u128(101),
                username: "Clicker".into(),
                properties: Vec::new(),
                x: 0.5,
                y: 64.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
                hp: 20.0,
                food: 20,
                saturation: 5.0,
                xp: crate::gameplay::xp::PlayerXpState::default(),
                on_ground: true,
                fall_start_y: None,
                dead,
                game_mode,
                dimension: DimensionId::Overworld,
                inventory: Vec::new(),
                selected_hotbar: 0,
                open_chest: None,
                chest_sync_tx: None,
                pending_teleport_id: None,
                pending_keep_alive: None,
                last_activity: std::sync::atomic::AtomicU64::new(crate::net::epoch_secs_now()),
                tx: tx.clone(),
                chunk_batch_state: ChunkBatchState::default(),
                pending_chunks: std::collections::VecDeque::new(),
            },
        );
        let inventory = Arc::new(std::sync::Mutex::new(PlayerInventory::new_with_registries(
            Arc::clone(&state.registries),
        )));
        let mut open_chest_pos = None;
        let mut open_furnace_pos = None;
        handle_use_item_on(
            &state,
            1,
            Uuid::from_u128(101),
            "Clicker",
            0.5,
            64.0,
            0.5,
            0.0,
            0.0,
            &inventory,
            &tx,
            &mut open_chest_pos,
            &mut open_furnace_pos,
            UseItemOn {
                hand: VarInt(0),
                location,
                face: VarInt(1),
                cursor_x: 0.5,
                cursor_y: 1.0,
                cursor_z: 0.5,
                inside_block: false,
                world_border_hit: false,
                sequence: VarInt(42),
            },
        )
        .await;
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("ack arrives")
            .expect("ack frame");
        (state, frame)
    }

    fn ack_sequence(frame: &bytes::Bytes) -> i32 {
        use rad_core::packet::Packet as _;
        let mut buf = bytes::BytesMut::new();
        buf.extend_from_slice(frame);
        let raw = rad_core::codec::decode_frame(&mut buf, DEFAULT_MAX_PACKET_SIZE)
            .expect("framed ack")
            .expect("ack packet present");
        assert_eq!(raw.id, AcknowledgeBlockChange::ID);
        raw.decode_as::<AcknowledgeBlockChange>()
            .expect("ack body")
            .sequence
            .0
    }

    #[tokio::test]
    async fn out_of_reach_click_acks_without_loading_chunk() {
        // A8 DoS regression: a far-away click must be rejected on pure
        // reach math (ack only) instead of generating its chunk under
        // the world write lock via `get_block_in`.
        let far = BlockPos::new(10_000, 64, 10_000);
        let (state, frame) = run_use_item_on_click(false, 0, far).await;
        assert_eq!(ack_sequence(&frame), 42, "rejected click still acks");
        let world = state.world.read();
        assert_eq!(
            world.cached_chunk_count(),
            0,
            "far click must not load/generate any chunk"
        );
        assert!(
            world
                .cached_block_in(DimensionId::Overworld, far.x, far.y, far.z)
                .is_none(),
            "far click target chunk must stay absent"
        );
    }

    #[tokio::test]
    async fn dead_and_spectator_clicks_ack_without_touching_world() {
        // In-reach click target (0, 64, 2) from (0.5, 64, 0.5) yaw 0:
        // only the top-level `actor_inactive` guard (dead, or spectator
        // mode 3) keeps the world untouched; without it the handler
        // would read (and thus load) the clicked chunk.
        for (dead, mode) in [(true, 0_u8), (false, 3_u8)] {
            let (state, frame) = run_use_item_on_click(dead, mode, BlockPos::new(0, 64, 2)).await;
            assert_eq!(
                ack_sequence(&frame),
                42,
                "dead={dead} mode={mode} still acks"
            );
            assert_eq!(
                state.world.read().cached_chunk_count(),
                0,
                "dead={dead} mode={mode} must not reach world access"
            );
        }
    }
}
