//! Vanilla-compatible Nether and End portal construction, validation, and linking.

use std::collections::{HashSet, VecDeque};

use crate::registries::state_in_entry;
use crate::world::WorldState;
use crate::world::anvil::{MAX_WORLD_Y, MIN_WORLD_Y};
use crate::world::worldgen::DimensionId;

const MIN_PORTAL_WIDTH: i32 = 2;
const MAX_PORTAL_WIDTH: i32 = 21;
const MIN_PORTAL_HEIGHT: i32 = 3;
const MAX_PORTAL_HEIGHT: i32 = 21;

/// Horizontal blocks an Overworld block maps to in the Nether (vanilla
/// 1:8 portal compression; Y is never scaled).
pub const OVERWORLD_TO_NETHER_DIVISOR: i32 = 8;
/// Half-width (in target-dimension blocks) of the existing-portal search
/// box around the scaled arrival point. Vanilla searches a ~128-block
/// POI radius; this server has no portal POI index, so the search stays
/// bounded at ±16 blocks (≈70k cell probes worst case) — widen only
/// with an index or a measured budget.
pub const PORTAL_SEARCH_RADIUS: i32 = 16;
/// Vertical half-window (blocks) of the existing-portal search around
/// the scaled arrival Y, clamped to the target dimension's window.
pub const PORTAL_SEARCH_Y_WINDOW: i32 = 32;

/// Maps Overworld `(x, z)` to Nether `(x, z)` with euclidean division
/// so negative coordinates round toward −∞ like vanilla block coords
/// (768 overworld → 96 nether; −768 → −96).
#[must_use]
pub const fn overworld_to_nether_coords(x: i32, z: i32) -> (i32, i32) {
    (
        x.div_euclid(OVERWORLD_TO_NETHER_DIVISOR),
        z.div_euclid(OVERWORLD_TO_NETHER_DIVISOR),
    )
}

/// Maps Nether `(x, z)` back to Overworld `(x, z)`, saturating at the
/// `i32` bounds instead of overflowing (the 1:8 inverse of
/// [`overworld_to_nether_coords`]).
#[must_use]
pub const fn nether_to_overworld_coords(x: i32, z: i32) -> (i32, i32) {
    (
        x.saturating_mul(OVERWORLD_TO_NETHER_DIVISOR),
        z.saturating_mul(OVERWORLD_TO_NETHER_DIVISOR),
    )
}

/// Scaled arrival `(dimension, x, z)` for a player entering a Nether
/// portal at `(x, *, z)` in `from`. Overworld↔Nether only; anything
/// involving the End maps to itself (End travel uses the dedicated
/// portal/platform logic, never 1:8 scaling).
#[must_use]
pub const fn portal_arrival(from: DimensionId, x: i32, z: i32) -> (DimensionId, i32, i32) {
    match from {
        DimensionId::Overworld => {
            let (nx, nz) = overworld_to_nether_coords(x, z);
            (DimensionId::Nether, nx, nz)
        }
        DimensionId::Nether => {
            let (ox, oz) = nether_to_overworld_coords(x, z);
            (DimensionId::Overworld, ox, oz)
        }
        DimensionId::End => (DimensionId::End, x, z),
    }
}

/// List of `(x, y, z, block_state)` updates produced by portal operations.
pub type PortalBlockUpdates = Vec<(i32, i32, i32, u16)>;

/// Attempts to light a Nether portal containing `(x, y, z)` along the X or Z axis.
pub fn try_light_nether_portal(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
) -> Vec<(i32, i32, i32, u16)> {
    if !matches!(dim, DimensionId::Overworld | DimensionId::Nether) {
        return Vec::new();
    }
    let regs = std::sync::Arc::clone(world.registries());
    let Some(obsidian) = regs.block_by_name("minecraft:obsidian") else {
        return Vec::new();
    };
    let Some(portal) = regs.block_by_name("minecraft:nether_portal") else {
        return Vec::new();
    };

    for is_x_axis in [true, false] {
        if let Some(updates) = try_light_axis(world, dim, x, y, z, is_x_axis, &obsidian, &portal) {
            return updates;
        }
    }
    Vec::new()
}

#[allow(clippy::too_many_arguments)]
fn try_light_axis(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    is_x_axis: bool,
    obsidian: &rad_core::registry_provider::BlockRegistryEntry,
    portal: &rad_core::registry_provider::BlockRegistryEntry,
) -> Option<Vec<(i32, i32, i32, u16)>> {
    let regs = std::sync::Arc::clone(world.registries());
    let is_interior_replaceable = |st: u16| -> bool {
        regs.is_air_state(st) || st == regs.blocks.fire.default_state || state_in_entry(portal, st)
    };
    let is_obs = |st: u16| state_in_entry(obsidian, st);

    let get_at = |w: &mut WorldState, u: i32, py: i32| -> u16 {
        if is_x_axis {
            w.get_block_in(dim, u, py, z)
        } else {
            w.get_block_in(dim, x, py, u)
        }
    };

    let origin_u = if is_x_axis { x } else { z };
    if !is_interior_replaceable(get_at(world, origin_u, y)) {
        return None;
    }

    // Find bottom obsidian.
    let mut bottom_y = y;
    while bottom_y > MIN_WORLD_Y && is_interior_replaceable(get_at(world, origin_u, bottom_y - 1)) {
        if y - (bottom_y - 1) >= MAX_PORTAL_HEIGHT {
            return None;
        }
        bottom_y -= 1;
    }
    if bottom_y <= MIN_WORLD_Y || !is_obs(get_at(world, origin_u, bottom_y - 1)) {
        return None;
    }

    // Find left and right bounds along U at bottom_y.
    let mut min_u = origin_u;
    while is_interior_replaceable(get_at(world, min_u - 1, bottom_y)) {
        if origin_u - (min_u - 1) >= MAX_PORTAL_WIDTH {
            return None;
        }
        min_u -= 1;
    }
    if !is_obs(get_at(world, min_u - 1, bottom_y)) {
        return None;
    }

    let mut max_u = origin_u;
    while is_interior_replaceable(get_at(world, max_u + 1, bottom_y)) {
        if (max_u + 1) - min_u + 1 > MAX_PORTAL_WIDTH {
            return None;
        }
        max_u += 1;
    }
    if !is_obs(get_at(world, max_u + 1, bottom_y)) {
        return None;
    }

    let width = max_u - min_u + 1;
    if !(MIN_PORTAL_WIDTH..=MAX_PORTAL_WIDTH).contains(&width) {
        return None;
    }

    // Find top obsidian.
    let mut top_y = bottom_y;
    while top_y < MAX_WORLD_Y && is_interior_replaceable(get_at(world, min_u, top_y + 1)) {
        if (top_y + 1) - bottom_y + 1 > MAX_PORTAL_HEIGHT {
            return None;
        }
        top_y += 1;
    }
    let height = top_y - bottom_y + 1;
    if !(MIN_PORTAL_HEIGHT..=MAX_PORTAL_HEIGHT).contains(&height) {
        return None;
    }

    // Verify full obsidian frame (bottom, top, left, right) and replaceable interior.
    for u in min_u..=max_u {
        if !is_obs(get_at(world, u, bottom_y - 1)) || !is_obs(get_at(world, u, top_y + 1)) {
            return None;
        }
        for py in bottom_y..=top_y {
            if !is_interior_replaceable(get_at(world, u, py)) {
                return None;
            }
        }
    }
    for py in bottom_y..=top_y {
        if !is_obs(get_at(world, min_u - 1, py)) || !is_obs(get_at(world, max_u + 1, py)) {
            return None;
        }
    }

    let portal_state = if is_x_axis {
        portal.min_state
    } else {
        (portal.min_state + 1).min(portal.max_state)
    };
    let mut updates = Vec::with_capacity((width * height) as usize);
    for u in min_u..=max_u {
        for py in bottom_y..=top_y {
            let (wx, wz) = if is_x_axis { (u, z) } else { (x, u) };
            if world.set_block_in(dim, wx, py, wz, portal_state) {
                updates.push((wx, py, wz, portal_state));
            }
        }
    }
    Some(updates)
}

/// Clears all connected `minecraft:nether_portal` blocks when a portal block or adjacent obsidian breaks.
pub fn invalidate_broken_nether_portal(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
) -> Vec<(i32, i32, i32, u16)> {
    let regs = std::sync::Arc::clone(world.registries());
    let Some(portal) = regs.block_by_name("minecraft:nether_portal") else {
        return Vec::new();
    };
    let air = regs.blocks.air.default_state;

    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    for (nx, ny, nz) in [
        (x + 1, y, z),
        (x - 1, y, z),
        (x, y + 1, z),
        (x, y - 1, z),
        (x, y, z + 1),
        (x, y, z - 1),
    ] {
        if state_in_entry(&portal, world.get_block_in(dim, nx, ny, nz))
            && visited.insert((nx, ny, nz))
        {
            queue.push_back((nx, ny, nz));
        }
    }

    let mut updates = Vec::new();
    while let Some((px, py, pz)) = queue.pop_front() {
        if !state_in_entry(&portal, world.get_block_in(dim, px, py, pz)) {
            continue;
        }
        if world.set_block_in(dim, px, py, pz, air) {
            updates.push((px, py, pz, air));
        }
        for (nx, ny, nz) in [
            (px + 1, py, pz),
            (px - 1, py, pz),
            (px, py + 1, pz),
            (px, py - 1, pz),
            (px, py, pz + 1),
            (px, py, pz - 1),
        ] {
            if state_in_entry(&portal, world.get_block_in(dim, nx, ny, nz))
                && visited.insert((nx, ny, nz))
            {
                queue.push_back((nx, ny, nz));
            }
        }
    }
    updates
}

/// Checks if placing an Eye of Ender in `(frame_x, frame_y, frame_z)` completes a 3x3 End Portal ring.
pub fn try_activate_end_portal(
    world: &mut WorldState,
    dim: DimensionId,
    frame_x: i32,
    frame_y: i32,
    frame_z: i32,
) -> Vec<(i32, i32, i32, u16)> {
    let regs = std::sync::Arc::clone(world.registries());
    let Some(frame) = regs.block_by_name("minecraft:end_portal_frame") else {
        return Vec::new();
    };
    let Some(end_portal) = regs.block_by_name("minecraft:end_portal") else {
        return Vec::new();
    };

    let is_eye_frame =
        |st: u16| -> bool { state_in_entry(&frame, st) && st < frame.min_state.saturating_add(4) };

    // Test candidate 3x3 centers around the newly eyed frame block.
    for cx in (frame_x - 2)..=(frame_x + 2) {
        for cz in (frame_z - 2)..=(frame_z + 2) {
            let mut ring_ok = true;
            for offset in -1..=1 {
                let coords = [
                    (cx + offset, frame_y, cz - 2),
                    (cx + offset, frame_y, cz + 2),
                    (cx - 2, frame_y, cz + offset),
                    (cx + 2, frame_y, cz + offset),
                ];
                for (fx, fy, fz) in coords {
                    if !is_eye_frame(world.get_block_in(dim, fx, fy, fz)) {
                        ring_ok = false;
                        break;
                    }
                }
                if !ring_ok {
                    break;
                }
            }
            if ring_ok {
                let mut updates = Vec::with_capacity(9);
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        if world.set_block_in(
                            dim,
                            cx + dx,
                            frame_y,
                            cz + dz,
                            end_portal.default_state,
                        ) {
                            updates.push((cx + dx, frame_y, cz + dz, end_portal.default_state));
                        }
                    }
                }
                return updates;
            }
        }
    }
    Vec::new()
}

/// Finds an existing Nether portal near `(target_x, target_y, target_z)` or creates a 2x3 portal frame.
pub fn find_or_create_nether_portal(
    world: &mut WorldState,
    target_dim: DimensionId,
    target_x: i32,
    target_y: i32,
    target_z: i32,
) -> ((f64, f64, f64), PortalBlockUpdates) {
    let regs = std::sync::Arc::clone(world.registries());
    let Some(portal) = regs.block_by_name("minecraft:nether_portal") else {
        return (
            (
                f64::from(target_x) + 0.5,
                f64::from(target_y),
                f64::from(target_z) + 0.5,
            ),
            Vec::new(),
        );
    };

    // Search nearby for an existing portal. The Y band is clamped to
    // the target dimension's own window (±[`PORTAL_SEARCH_Y_WINDOW`]
    // around the arrival Y, further capped at Y 120 for the Overworld
    // to keep the probe count bounded) so Nether searches never probe
    // below Y 0 or above the bedrock ceiling.
    let dim_min_y = target_dim.min_y();
    let dim_max_y = dim_min_y + target_dim.height() - 1;
    let search_y_lo = (target_y - PORTAL_SEARCH_Y_WINDOW).max(dim_min_y + 4);
    let search_y_hi = (target_y + PORTAL_SEARCH_Y_WINDOW).min(dim_max_y).min(120);
    let mut best: Option<(i64, i32, i32, i32)> = None;
    for dx in -PORTAL_SEARCH_RADIUS..=PORTAL_SEARCH_RADIUS {
        for dz in -PORTAL_SEARCH_RADIUS..=PORTAL_SEARCH_RADIUS {
            let x = target_x + dx;
            let z = target_z + dz;
            for y in search_y_lo..=search_y_hi {
                if state_in_entry(&portal, world.get_block_in(target_dim, x, y, z)) {
                    let dist_sq = i64::from(dx) * i64::from(dx)
                        + i64::from(dz) * i64::from(dz)
                        + i64::from(y - target_y) * i64::from(y - target_y);
                    if best.is_none_or(|(bd, _, _, _)| dist_sq < bd) {
                        best = Some((dist_sq, x, y, z));
                    }
                }
            }
        }
    }
    if let Some((_, px, mut py, pz)) = best {
        while py > dim_min_y + 1
            && state_in_entry(&portal, world.get_block_in(target_dim, px, py - 1, pz))
        {
            py -= 1;
        }
        return (
            (f64::from(px) + 0.5, f64::from(py), f64::from(pz) + 0.5),
            Vec::new(),
        );
    }

    let Some(obsidian) = regs.block_by_name("minecraft:obsidian") else {
        return (
            (
                f64::from(target_x) + 0.5,
                f64::from(target_y),
                f64::from(target_z) + 0.5,
            ),
            Vec::new(),
        );
    };
    let air = regs.blocks.air.default_state;
    // Clamp into the target dimension's window (Nether arrivals from a
    // deep Overworld portal must not land at negative Y); the 110 cap
    // keeps created portals below the Nether bedrock ceiling. The
    // creation pass below overwrites a 4x3x4 volume with obsidian/air,
    // which also guarantees a lava/water-free platform in the Nether.
    let base_y = target_y.clamp(dim_min_y + 8, 110.min(dim_max_y - 8));
    let mut updates = Vec::new();

    // Clear 3x4x3 interior around the new portal and ensure obsidian floor/frame.
    for dx in -1..=2 {
        for dz in -1..=1 {
            if world.set_block_in(
                target_dim,
                target_x + dx,
                base_y - 1,
                target_z + dz,
                obsidian.default_state,
            ) {
                updates.push((
                    target_x + dx,
                    base_y - 1,
                    target_z + dz,
                    obsidian.default_state,
                ));
            }
            for dy in 0..=3 {
                if world.set_block_in(target_dim, target_x + dx, base_y + dy, target_z + dz, air) {
                    updates.push((target_x + dx, base_y + dy, target_z + dz, air));
                }
            }
        }
    }
    for dx in -1..=2 {
        for dy in -1..=3 {
            let is_border = dx == -1 || dx == 2 || dy == -1 || dy == 3;
            let st = if is_border {
                obsidian.default_state
            } else {
                portal.min_state
            };
            if world.set_block_in(target_dim, target_x + dx, base_y + dy, target_z, st) {
                updates.push((target_x + dx, base_y + dy, target_z, st));
            }
        }
    }

    (
        (
            f64::from(target_x) + 0.5,
            f64::from(base_y),
            f64::from(target_z) + 0.5,
        ),
        updates,
    )
}

/// End-gateway teleport distance (blocks), re-exported from the End
/// generator (single source with the outer gateway ring placement).
pub const END_GATEWAY_TELEPORT_DISTANCE: i32 =
    crate::world_core::worldgen::vanilla::end::END_GATEWAY_TELEPORT_DISTANCE;
/// Cooldown (ticks) the portal-travel tick should apply after a gateway
/// teleport, matching the End-portal cooldown already used there. The
/// travel check itself lives in the net tick (see
/// [`resolve_end_gateway_teleport`] doc); this constant is the value it
/// must store into the per-player portal state.
pub const END_GATEWAY_COOLDOWN_TICKS: u16 = 40;

/// Pure gateway partner target (block coords) for an entry gateway block
/// at `(entry_x, entry_y, entry_z)`:
///
/// - main-ring side (horizontal distance from origin
///   `<= END_GATEWAY_RADIUS + END_GATEWAY_TELEPORT_DISTANCE / 2`): the
///   point [`END_GATEWAY_TELEPORT_DISTANCE`] further out along the same
///   radial direction — i.e. on the outer partner ring (vanilla-ish:
///   gateways fling the traveller ~1024 blocks away from the main
///   island).
/// - outer side: the nearest main-ring gateway position, nudged 3 blocks
///   toward the origin so the safe-landing search does not centre on
///   the gateway block itself (return trip).
///
/// `None` only for a (never generated) entry essentially at the origin,
/// where no radial direction exists.
#[must_use]
pub fn end_gateway_target(entry_x: i32, entry_y: i32, entry_z: i32) -> Option<(i32, i32, i32)> {
    use crate::world_core::worldgen::vanilla::end::{
        END_GATEWAY_RADIUS, END_GATEWAY_Y, end_gateway_positions,
    };
    let _ = entry_y;
    let dist = (f64::from(entry_x).powi(2) + f64::from(entry_z).powi(2)).sqrt();
    if dist < 1.0 {
        return None;
    }
    let threshold = f64::from(END_GATEWAY_RADIUS + END_GATEWAY_TELEPORT_DISTANCE / 2);
    if dist <= threshold {
        let target_dist = dist + f64::from(END_GATEWAY_TELEPORT_DISTANCE);
        Some((
            (f64::from(entry_x) / dist * target_dist).round() as i32,
            END_GATEWAY_Y,
            (f64::from(entry_z) / dist * target_dist).round() as i32,
        ))
    } else {
        let nearest = end_gateway_positions()
            .into_iter()
            .min_by_key(|&(gx, _, gz)| {
                let dx = gx - entry_x;
                let dz = gz - entry_z;
                dx * dx + dz * dz
            })?;
        let (gx, _, gz) = nearest;
        let gdist = (f64::from(gx).powi(2) + f64::from(gz).powi(2)).sqrt();
        let inward = (gdist - 3.0).max(1.0);
        Some((
            (f64::from(gx) / gdist * inward).round() as i32,
            END_GATEWAY_Y,
            (f64::from(gz) / gdist * inward).round() as i32,
        ))
    }
}

/// `true` when the block at the entity's feet or waist is an End gateway
/// portal block. Simplified entry volume (documented): the gateway
/// block is one cell tall on its pedestal, so feet-or-waist contact is
/// the travel trigger; no velocity/pearl conditions (see
/// [`resolve_end_gateway_teleport`]).
pub fn player_in_end_gateway(world: &mut WorldState, x: f64, y: f64, z: f64) -> bool {
    let regs_world = world.registries();
    let Some(gateway) = regs_world.block_by_name("minecraft:end_gateway") else {
        return false;
    };
    let bx = x.floor() as i32;
    let by = y.floor() as i32;
    let bz = z.floor() as i32;
    state_in_entry(&gateway, world.get_block_in(DimensionId::End, bx, by, bz))
        || state_in_entry(
            &gateway,
            world.get_block_in(DimensionId::End, bx, by + 1, bz),
        )
}

/// Resolves an End-gateway teleport for a player at `(x, y, z)` in
/// `dim`: `Some(destination)` when the player is inside a gateway block
/// (feet or waist), `None` otherwise (wrong dimension, no gateway block
/// in the registry, or not actually in a gateway).
///
/// Travel rules implemented (simplified, documented):
/// - Same dimension (End → End); direction decided by radial distance
///   in [`end_gateway_target`] (main ring → ~1024 blocks further out on
///   the outer partner ring; outer ring → back near the main ring).
/// - Landing: deterministic bounded search (±16 horizontal, Y window
///   around the gateway Y) for the nearest column with a solid top and
///   two non-solid blocks above; falls back to open air at the target
///   (the player then falls to the island below) when no column
///   qualifies — e.g. partner ring over void between outer islands
///   (vanilla also just drops the traveller near the target island).
/// - Cooldown/pearl conditions simplified: the caller (portal travel
///   tick) applies [`END_GATEWAY_COOLDOWN_TICKS`] of portal cooldown so
///   the traveller cannot bounce straight back; gateway entry by
///   non-player entities (thrown ender pearls, mobs) is not handled
///   (players only) — both are coordinator wiring TODOs in `net/tick.rs`.
///
/// Wiring point: call from the existing portal travel check
/// (`step_player_portals_with_scratch`) after its End-portal branch and
/// before its Nether branch, gated on this returning `Some` and the
/// player's portal cooldown being `0`; then switch the player to the
/// returned position (same dimension) exactly like its transitions.
pub fn resolve_end_gateway_teleport(
    world: &mut WorldState,
    dim: DimensionId,
    x: f64,
    y: f64,
    z: f64,
) -> Option<(f64, f64, f64)> {
    if !matches!(dim, DimensionId::End) || !player_in_end_gateway(world, x, y, z) {
        return None;
    }
    let bx = x.floor() as i32;
    let by = y.floor() as i32;
    let bz = z.floor() as i32;
    let regs_world = world.registries();
    let gateway = regs_world.block_by_name("minecraft:end_gateway")?;
    let feet_is_gateway = state_in_entry(&gateway, world.get_block_in(dim, bx, by, bz));
    let entry = if feet_is_gateway {
        (bx, by, bz)
    } else {
        (bx, by + 1, bz)
    };
    let (tx, ty, tz) = end_gateway_target(entry.0, entry.1, entry.2)?;
    Some(find_end_gateway_landing(world, dim, tx, ty, tz))
}

/// Deterministic bounded landing search around a gateway target block:
/// nearest column (by horizontal distance, then dx/dz) whose highest
/// solid block in the Y window has two non-solid blocks above it.
/// Bounded at ±16 horizontal / +16..-32 vertical (~70k cell probes worst
/// case, teleport-frequency only — never on the per-tick hot path when
/// no gateway is involved). Falls back to air above the target.
fn find_end_gateway_landing(
    world: &mut WorldState,
    dim: DimensionId,
    tx: i32,
    ty: i32,
    tz: i32,
) -> (f64, f64, f64) {
    let regs = std::sync::Arc::clone(world.registries());
    let provider = regs.provider();
    let gateway = regs.block_by_name("minecraft:end_gateway");
    let is_solid = |st: u16| {
        crate::world::physics::is_solid_block_with(st, provider.as_ref()).unwrap_or(st != 0)
    };
    let mut columns: Vec<(i32, i32, i32)> = Vec::with_capacity(33 * 33);
    for dx in -16..=16 {
        for dz in -16..=16 {
            columns.push((dx * dx + dz * dz, dx, dz));
        }
    }
    columns.sort_unstable();
    for (_, dx, dz) in columns {
        let (cx, cz) = (tx + dx, tz + dz);
        for y in (ty - 32..=ty + 16).rev() {
            let st = world.get_block_in(dim, cx, y, cz);
            if !is_solid(st) {
                continue;
            }
            let above1 = world.get_block_in(dim, cx, y + 1, cz);
            let above2 = world.get_block_in(dim, cx, y + 2, cz);
            let above_is_gateway = gateway
                .as_ref()
                .is_some_and(|g| state_in_entry(g, above1) || state_in_entry(g, above2));
            if !is_solid(above1) && !is_solid(above2) && !above_is_gateway {
                return (f64::from(cx) + 0.5, f64::from(y + 1), f64::from(cz) + 0.5);
            }
            break; // only the column's top solid block qualifies
        }
    }
    (f64::from(tx) + 0.5, f64::from(ty + 1), f64::from(tz) + 0.5)
}

/// Ensures the Vanilla 5x5 obsidian spawn platform at `(100, 48, 0)` exists in The End.
///
/// Idempotent: when the complete platform is already present this is a
/// no-op returning no updates, so repeat transits never clear blocks a
/// player placed on the platform (vanilla builds the platform once, on
/// first arrival in a freshly generated chunk).
pub fn ensure_end_spawn_platform(world: &mut WorldState) -> Vec<(i32, i32, i32, u16)> {
    let regs = std::sync::Arc::clone(world.registries());
    let Some(obsidian) = regs.block_by_name("minecraft:obsidian") else {
        return Vec::new();
    };
    let platform_complete = (98..=102).all(|x| {
        (-2..=2).all(|z| state_in_entry(&obsidian, world.get_block_in(DimensionId::End, x, 48, z)))
    });
    if platform_complete {
        return Vec::new();
    }
    let air = regs.blocks.air.default_state;
    let mut updates = Vec::new();
    for x in 98..=102 {
        for z in -2..=2 {
            if world.set_block_in(DimensionId::End, x, 48, z, obsidian.default_state) {
                updates.push((x, 48, z, obsidian.default_state));
            }
            for y in 49..=51 {
                if world.set_block_in(DimensionId::End, x, y, z, air) {
                    updates.push((x, y, z, air));
                }
            }
        }
    }
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gameplay::entity::MobKind;

    #[test]
    fn portal_coordinate_scaling_both_directions() {
        // The canonical 1:8 example, both directions.
        assert_eq!(overworld_to_nether_coords(768, -768), (96, -96));
        assert_eq!(nether_to_overworld_coords(96, -96), (768, -768));
        // Euclidean division: partial blocks round toward −∞, matching
        // vanilla block-coordinate floors on negative axes.
        assert_eq!(overworld_to_nether_coords(7, -7), (0, -1));
        assert_eq!(overworld_to_nether_coords(-1, 8), (-1, 1));
        // Saturation instead of overflow at the extremes.
        assert_eq!(
            nether_to_overworld_coords(i32::MAX, i32::MIN),
            (i32::MAX, i32::MIN)
        );
        // Direction dispatch, including the End pass-through.
        assert_eq!(
            portal_arrival(DimensionId::Overworld, 768, 16),
            (DimensionId::Nether, 96, 2)
        );
        assert_eq!(
            portal_arrival(DimensionId::Nether, 96, 2),
            (DimensionId::Overworld, 768, 16)
        );
        assert_eq!(
            portal_arrival(DimensionId::End, 5, -5),
            (DimensionId::End, 5, -5)
        );
    }

    #[test]
    fn vanilla_mob_roster_parses_all_common_entities() {
        for (name, expected, hostile) in [
            ("minecraft:zombie", MobKind::Zombie, true),
            ("minecraft:skeleton", MobKind::Skeleton, true),
            ("minecraft:creeper", MobKind::Creeper, true),
            ("minecraft:spider", MobKind::Spider, true),
            ("minecraft:enderman", MobKind::Enderman, false),
            ("minecraft:pig", MobKind::Pig, false),
            ("minecraft:cow", MobKind::Cow, false),
            ("minecraft:sheep", MobKind::Sheep, false),
            ("minecraft:chicken", MobKind::Chicken, false),
            ("minecraft:villager", MobKind::Villager, false),
            ("minecraft:iron_golem", MobKind::IronGolem, false),
        ] {
            let parsed = MobKind::from_resource_name(name).expect(name);
            assert_eq!(parsed, expected);
            assert_eq!(parsed.is_hostile(), hostile);
            assert_eq!(parsed.resource_name(), name);
        }
    }

    #[test]
    fn nether_and_end_portals_work_with_real_registries() {
        let pkg_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/package-check/versions/26.3");
        if !pkg_dir.is_dir() {
            return;
        }
        let Ok(pkg) =
            rad_core::version_package::LoadedVersionPackage::load_from_package_dir(&pkg_dir)
        else {
            return;
        };
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::ArcPackageRegistryProvider(
                std::sync::Arc::new(pkg),
            ));
        let regs = std::sync::Arc::new(
            crate::registries::Version26_3Registries::from_provider(provider, true)
                .expect("load real 26.3 registries"),
        );
        let mut world = WorldState::new_with_registries(None, regs.clone());

        let obsidian = regs
            .block_by_name("minecraft:obsidian")
            .unwrap()
            .default_state;
        let portal = regs.block_by_name("minecraft:nether_portal").unwrap();

        // Build 4x5 obsidian frame along X axis at z = 0, x in 0..=3, y in 64..=68.
        for x in 0..=3 {
            for y in 64..=68 {
                if x == 0 || x == 3 || y == 64 || y == 68 {
                    assert!(world.set_block_in(DimensionId::Overworld, x, y, 0, obsidian));
                }
            }
        }
        let lit = try_light_nether_portal(&mut world, DimensionId::Overworld, 1, 65, 0);
        assert_eq!(lit.len(), 6);
        assert!(state_in_entry(
            &portal,
            world.get_block_in(DimensionId::Overworld, 2, 67, 0)
        ));

        // Breaking a frame block clears all 6 portal blocks.
        assert!(world.set_block_in(DimensionId::Overworld, 0, 65, 0, 0));
        let cleared = invalidate_broken_nether_portal(&mut world, DimensionId::Overworld, 0, 65, 0);
        assert_eq!(cleared.len(), 6);
        assert_eq!(world.get_block_in(DimensionId::Overworld, 2, 67, 0), 0);

        // End spawn platform check.
        let platform = ensure_end_spawn_platform(&mut world);
        assert!(!platform.is_empty());
        assert_eq!(world.get_block_in(DimensionId::End, 100, 48, 0), obsidian);
        assert_eq!(world.get_block_in(DimensionId::End, 100, 49, 0), 0);
    }

    /// Registries for frame-rule tests: the synthetic provider when it
    /// carries the portal blocks, else the packaged 26.3 data when
    /// present. `None` (test skips) only when neither is available.
    fn portal_test_registries() -> Option<std::sync::Arc<crate::registries::Version26_3Registries>>
    {
        let has_portal_blocks = |regs: &crate::registries::Version26_3Registries| {
            regs.block_by_name("minecraft:obsidian").is_some()
                && regs.block_by_name("minecraft:nether_portal").is_some()
                && regs.block_by_name("minecraft:crying_obsidian").is_some()
                && regs.block_by_name("minecraft:stone").is_some()
        };
        if let Ok(regs) = crate::registries::Version26_3Registries::from_provider(
            std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider()),
            true,
        ) {
            let regs = std::sync::Arc::new(regs);
            if has_portal_blocks(&regs) {
                return Some(regs);
            }
        }
        let pkg_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/package-check/versions/26.3");
        if !pkg_dir.is_dir() {
            return None;
        }
        let pkg = rad_core::version_package::LoadedVersionPackage::load_from_package_dir(&pkg_dir)
            .ok()?;
        let provider: std::sync::Arc<dyn rad_core::registry_provider::RegistryProvider> =
            std::sync::Arc::new(crate::registries::ArcPackageRegistryProvider(
                std::sync::Arc::new(pkg),
            ));
        let regs = crate::registries::Version26_3Registries::from_provider(provider, true).ok()?;
        let regs = std::sync::Arc::new(regs);
        has_portal_blocks(&regs).then_some(regs)
    }

    #[test]
    fn portal_frame_corners_may_be_non_obsidian_and_crying_obsidian_is_rejected() {
        let Some(regs) = portal_test_registries() else {
            return;
        };
        let mut world = WorldState::new_with_registries(None, regs.clone());
        let obsidian = regs
            .block_by_name("minecraft:obsidian")
            .unwrap()
            .default_state;
        let crying = regs
            .block_by_name("minecraft:crying_obsidian")
            .unwrap()
            .default_state;
        let stone = regs.block_by_name("minecraft:stone").unwrap().default_state;
        let portal = regs.block_by_name("minecraft:nether_portal").unwrap();

        // 4x5 frame along X at z=0 with stone corners (vanilla allows
        // any solid block in the corners) must light.
        for x in 0..=3 {
            for y in 64..=68 {
                let corner = (x == 0 || x == 3) && (y == 64 || y == 68);
                if x == 0 || x == 3 || y == 64 || y == 68 {
                    let block = if corner { stone } else { obsidian };
                    assert!(world.set_block_in(DimensionId::Overworld, x, y, 0, block));
                }
            }
        }
        let lit = try_light_nether_portal(&mut world, DimensionId::Overworld, 1, 65, 0);
        assert_eq!(lit.len(), 6);

        // Rebuild with crying obsidian in a frame edge (a real frame
        // block, not a corner): lighting must fail.
        let cleared = invalidate_broken_nether_portal(&mut world, DimensionId::Overworld, 1, 65, 0);
        assert_eq!(cleared.len(), 6);
        assert!(world.set_block_in(DimensionId::Overworld, 0, 66, 0, crying));
        let relit = try_light_nether_portal(&mut world, DimensionId::Overworld, 1, 65, 0);
        assert!(relit.is_empty(), "crying obsidian must not form a frame");
        assert!(!state_in_entry(
            &portal,
            world.get_block_in(DimensionId::Overworld, 1, 65, 0)
        ));
    }

    #[test]
    fn end_spawn_platform_ensure_is_idempotent() {
        let Some(regs) = portal_test_registries() else {
            return;
        };
        let mut world = WorldState::new_with_registries(None, regs.clone());
        let first = ensure_end_spawn_platform(&mut world);
        assert!(!first.is_empty());
        let stone = regs.block_by_name("minecraft:stone").unwrap().default_state;
        assert!(world.set_block_in(DimensionId::End, 100, 50, 0, stone));
        let second = ensure_end_spawn_platform(&mut world);
        assert!(second.is_empty(), "second ensure must be a no-op");
        assert_eq!(world.get_block_in(DimensionId::End, 100, 50, 0), stone);
    }

    #[test]
    fn real_vanilla_chunk_decodes() {
        let dim_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../dist/RadServer/world/dimensions/minecraft/overworld");
        let pkg_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/package-check/versions/26.3");
        if !dim_dir.is_dir() || !pkg_dir.is_dir() {
            return;
        }
        let pkg = rad_core::version_package::LoadedVersionPackage::load_from_package_dir(&pkg_dir)
            .expect("load pkg");
        let provider = crate::registries::ArcPackageRegistryProvider(std::sync::Arc::new(pkg));
        for cx in -2..=2 {
            for cz in -2..=2 {
                if let Some(payload) =
                    crate::world::AnvilRegion::read_chunk_payload_checked(&dim_dir, cx, cz)
                        .expect("read payload")
                {
                    crate::world::anvil::ChunkColumn::decode_storage_bytes_checked_with(
                        &payload, &provider,
                    )
                    .unwrap_or_else(|e| panic!("decode real vanilla chunk ({cx}, {cz}): {e:?}"));
                }
            }
        }
    }
}
