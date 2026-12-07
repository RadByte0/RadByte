//! Neighbor-dependent block shape updates (`updateShape`).
//!
//! Only properties that depend on adjacent blocks are handled here: fence,
//! wall and pane connections plus the `snowy` flag. Orientation properties are
//! applied once at placement time in [`super::orient_block_on_place_with`].

use crate::registries::Version26_3Registries;
use crate::world::WorldState;
use crate::world::worldgen::DimensionId;

/// Horizontal neighbours as `(property, dx, dz)`.
const HORIZONTAL: [(&str, i32, i32); 4] = [
    ("north", 0, -1),
    ("south", 0, 1),
    ("west", -1, 0),
    ("east", 1, 0),
];

/// Returns `true` when `state` has properties that depend on its neighbours.
pub(crate) fn is_shape_sensitive(state: u16, regs: &Version26_3Registries) -> bool {
    let Some(block) = regs.block_by_state(state) else {
        return false;
    };
    let name = block.name.as_str();
    name.ends_with("_fence")
        || name.ends_with("_fence_gate")
        || name.ends_with("_wall")
        || name.ends_with("_pane")
        || name.ends_with("_stairs")
        || name == "minecraft:iron_bars"
        || name == "minecraft:chest"
        || name == "minecraft:trapped_chest"
        || regs.state_property(state, "snowy").is_some()
}

/// Recomputes neighbour-dependent properties of the block at `(x, y, z)`.
///
/// Returns `Some(new_state)` only when the state actually changes.
pub(crate) fn updated_shape_state(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    state: u16,
    regs: &Version26_3Registries,
) -> Option<u16> {
    let block = regs.block_by_state(state)?;
    let name = block.name.as_str();
    let mut props: Vec<(&str, &str)> = Vec::new();

    let is_fence = name.ends_with("_fence");
    let is_wall = name.ends_with("_wall");
    let is_pane = name.ends_with("_pane") || name == "minecraft:iron_bars";
    if is_wall {
        let mut sides = [false; 4];
        let above = world.get_block_in(dim, x, y + 1, z);
        for (index, (prop, dx, dz)) in HORIZONTAL.into_iter().enumerate() {
            if regs.state_property(state, prop).is_none() {
                continue;
            }
            let neighbor = world.get_block_in(dim, x + dx, y, z + dz);
            let (value, connected) = wall_side(neighbor, above, prop, regs);
            props.push((prop, value));
            sides[index] = connected;
        }
        if regs.state_property(state, "up").is_some() {
            // A straight N-S or E-W run has no centre post; corners and
            // junctions keep it.
            let straight = (sides[0] && sides[1] && !sides[2] && !sides[3])
                || (sides[2] && sides[3] && !sides[0] && !sides[1]);
            props.push(("up", if straight { "false" } else { "true" }));
        }
    } else if is_fence || is_pane {
        for (prop, dx, dz) in HORIZONTAL {
            if regs.state_property(state, prop).is_none() {
                continue;
            }
            let neighbor = world.get_block_in(dim, x + dx, y, z + dz);
            let connected = if is_pane {
                is_solid(neighbor, regs) || is_named(neighbor, regs, is_pane_like)
            } else {
                is_solid(neighbor, regs) || is_named(neighbor, regs, is_fence_like)
            };
            props.push((prop, if connected { "true" } else { "false" }));
        }
    }

    if name.ends_with("_fence_gate") && regs.state_property(state, "in_wall").is_some() {
        let facing = regs.state_property(state, "facing").unwrap_or("north");
        // Walls attach along the gate's width axis, perpendicular to `facing`.
        let attached = [clockwise(facing), counter_clockwise(facing)]
            .into_iter()
            .any(|direction| {
                let (dx, dz) = horizontal_offset(direction);
                is_named(world.get_block_in(dim, x + dx, y, z + dz), regs, |n| {
                    n.ends_with("_wall")
                })
            });
        props.push(("in_wall", if attached { "true" } else { "false" }));
    }

    if regs.state_property(state, "snowy").is_some() {
        let above = world.get_block_in(dim, x, y + 1, z);
        let snowy = is_named(above, regs, |n| {
            matches!(
                n,
                "minecraft:snow" | "minecraft:snow_block" | "minecraft:powder_snow"
            )
        });
        props.push(("snowy", if snowy { "true" } else { "false" }));
    }

    if name.ends_with("_stairs")
        && let Some(shape) = stairs_shape(world, dim, x, y, z, state, regs)
    {
        props.push(("shape", shape));
    }

    if (name == "minecraft:chest" || name == "minecraft:trapped_chest")
        && let Some(kind) = chest_type_after_update(world, dim, x, y, z, state, regs)
    {
        props.push(("type", kind));
    }

    if props.is_empty() {
        return None;
    }
    let updated = regs.state_with_properties(state, &props)?;
    (updated != state).then_some(updated)
}

fn horizontal_offset(direction: &str) -> (i32, i32) {
    match direction {
        "north" => (0, -1),
        "east" => (1, 0),
        "south" => (0, 1),
        _ => (-1, 0),
    }
}

fn clockwise(direction: &str) -> &'static str {
    match direction {
        "north" => "east",
        "east" => "south",
        "south" => "west",
        _ => "north",
    }
}

fn counter_clockwise(direction: &str) -> &'static str {
    match direction {
        "north" => "west",
        "east" => "north",
        "south" => "east",
        _ => "south",
    }
}

fn opposite(direction: &str) -> &'static str {
    match direction {
        "north" => "south",
        "east" => "west",
        "south" => "north",
        _ => "east",
    }
}

fn is_horizontal_axis(direction: &str) -> bool {
    direction == "north" || direction == "south"
}

/// Vanilla `StairsBlock.getStairsShape`: straight, inner/outer left/right.
fn stairs_shape(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    state: u16,
    regs: &Version26_3Registries,
) -> Option<&'static str> {
    let facing = regs.state_property(state, "facing")?;
    let half = regs.state_property(state, "half").unwrap_or("bottom");
    let (fx, fz) = horizontal_offset(facing);

    let front = world.get_block_in(dim, x + fx, y, z + fz);
    if is_named(front, regs, |name| name.ends_with("_stairs"))
        && regs.state_property(front, "half") == Some(half)
    {
        let front_facing = regs.state_property(front, "facing")?;
        if is_horizontal_axis(front_facing) != is_horizontal_axis(facing)
            && can_take_shape(state, world, dim, x, y, z, opposite(front_facing), regs)
        {
            return Some(if front_facing == counter_clockwise(facing) {
                "outer_left"
            } else {
                "outer_right"
            });
        }
    }

    let back = world.get_block_in(dim, x - fx, y, z - fz);
    if is_named(back, regs, |name| name.ends_with("_stairs"))
        && regs.state_property(back, "half") == Some(half)
    {
        let back_facing = regs.state_property(back, "facing")?;
        if is_horizontal_axis(back_facing) != is_horizontal_axis(facing)
            && can_take_shape(state, world, dim, x, y, z, back_facing, regs)
        {
            return Some(if back_facing == counter_clockwise(facing) {
                "inner_left"
            } else {
                "inner_right"
            });
        }
    }

    Some("straight")
}

#[allow(clippy::too_many_arguments)]
fn can_take_shape(
    state: u16,
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    direction: &str,
    regs: &Version26_3Registries,
) -> bool {
    let (dx, dz) = horizontal_offset(direction);
    let neighbor = world.get_block_in(dim, x + dx, y, z + dz);
    !is_named(neighbor, regs, |name| name.ends_with("_stairs"))
        || regs.state_property(neighbor, "facing") != regs.state_property(state, "facing")
        || regs.state_property(neighbor, "half") != regs.state_property(state, "half")
}

fn is_chest_of(state: u16, expected: &str, regs: &Version26_3Registries) -> bool {
    regs.block_by_state(state)
        .is_some_and(|block| block.name == expected)
}

/// Hinge side for a door being placed at `pos`, following vanilla `DoorBlock`:
/// the hinge sits on the side with a solid supporting block.
pub(crate) fn door_hinge_at(
    world: &mut WorldState,
    dim: DimensionId,
    pos: (i32, i32, i32),
    door_state: u16,
    regs: &Version26_3Registries,
) -> Option<&'static str> {
    let (x, y, z) = pos;
    let facing = regs.state_property(door_state, "facing")?;
    let (counter_x, counter_z, clock_x, clock_z) = match facing {
        "north" => (-1, 0, 1, 0),
        "east" => (0, -1, 0, 1),
        "south" => (1, 0, -1, 0),
        _ => (0, 1, 0, -1),
    };
    let is_support = |world: &mut WorldState, dx: i32, dz: i32| {
        [y, y + 1].into_iter().any(|check_y| {
            let neighbor = world.get_block_in(dim, x + dx, check_y, z + dz);
            crate::world::physics::block_collision_boxes_with(neighbor, regs.provider().as_ref())
                .is_some_and(|boxes| {
                    boxes
                        .iter()
                        .any(|b| b == &rad_version::shapes::BlockBox::FULL)
                })
        })
    };
    let left = is_support(world, counter_x, counter_z);
    let right = is_support(world, clock_x, clock_z);
    Some(if right && !left { "right" } else { "left" })
}

/// Connects adjacent chests into a left/right pair like vanilla `ChestBlock`.
///
/// Used when a chest is placed: the new chest takes `left`/`right` based on an
/// adjacent single chest with the same facing.
pub(crate) fn chest_type_for_placement(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    state: u16,
    regs: &Version26_3Registries,
) -> Option<&'static str> {
    let facing = regs.state_property(state, "facing")?;
    let block_name = regs.block_by_state(state)?.name;
    // The `left` half connects towards `clockwise(facing)` and the `right`
    // half towards `counter_clockwise(facing)` (vanilla `getConnectedDirection`).
    for (direction, result) in [
        (clockwise(facing), "left"),
        (counter_clockwise(facing), "right"),
    ] {
        let (dx, dz) = horizontal_offset(direction);
        let neighbor = world.get_block_in(dim, x + dx, y, z + dz);
        if is_chest_of(neighbor, &block_name, regs)
            && regs.state_property(neighbor, "facing") == Some(facing)
            && regs
                .state_property(neighbor, "type")
                .is_none_or(|kind| kind == "single")
        {
            return Some(result);
        }
    }
    Some("single")
}

/// Recomputes a chest's `type` after a neighbour changed.
fn chest_type_after_update(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    state: u16,
    regs: &Version26_3Registries,
) -> Option<&'static str> {
    let facing = regs.state_property(state, "facing")?;
    let block_name = regs.block_by_state(state)?.name;
    // Only the half that points back at us can pair with us: a `right` half at
    // our clockwise side, or a `left` half at our counter-clockwise side.
    let (clock_x, clock_z) = horizontal_offset(clockwise(facing));
    let clock = world.get_block_in(dim, x + clock_x, y, z + clock_z);
    if is_chest_of(clock, &block_name, regs)
        && regs.state_property(clock, "facing") == Some(facing)
        && regs.state_property(clock, "type") == Some("right")
    {
        return Some("left");
    }
    let (counter_x, counter_z) = horizontal_offset(counter_clockwise(facing));
    let counter = world.get_block_in(dim, x + counter_x, y, z + counter_z);
    if is_chest_of(counter, &block_name, regs)
        && regs.state_property(counter, "facing") == Some(facing)
        && regs.state_property(counter, "type") == Some("left")
    {
        return Some("right");
    }
    Some("single")
}

fn is_named(
    state: u16,
    regs: &Version26_3Registries,
    predicate: impl FnOnce(&str) -> bool,
) -> bool {
    regs.block_by_state(state)
        .is_some_and(|block| predicate(&block.name))
}

fn is_solid(state: u16, regs: &Version26_3Registries) -> bool {
    // Leaves have full-cube collision but are not sturdy for connections.
    if is_named(state, regs, |name| name.ends_with("_leaves")) {
        return false;
    }
    crate::world::physics::block_collision_boxes_with(state, regs.provider().as_ref()).is_some_and(
        |boxes| {
            boxes
                .iter()
                .any(|b| b == &crate::world::physics::BlockBox::FULL)
        },
    )
}

fn wall_side(
    neighbor: u16,
    above: u16,
    side: &str,
    regs: &Version26_3Registries,
) -> (&'static str, bool) {
    let connected =
        is_named(neighbor, regs, |name| name.ends_with("_wall")) || is_solid(neighbor, regs);
    if !connected {
        return ("none", false);
    }
    // The side rises to `tall` only when it supports a block above: either a
    // full cube or a wall whose matching side is also connected.
    let supported_above = is_solid(above, regs)
        || (is_named(above, regs, |name| name.ends_with("_wall"))
            && regs.state_property(above, side) != Some("none"));
    (if supported_above { "tall" } else { "low" }, true)
}

fn is_fence_like(name: &str) -> bool {
    name.ends_with("_fence") || name.ends_with("_fence_gate") || name.ends_with("_wall")
}

fn is_pane_like(name: &str) -> bool {
    name.ends_with("_pane") || name == "minecraft:iron_bars"
}
