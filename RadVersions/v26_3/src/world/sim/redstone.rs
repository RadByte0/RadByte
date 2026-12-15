//! Redstone wiring, pistons, switches, repeaters, TNT, and block placement orientation.

use super::*;

/// Redstone wire connection shape for each horizontal direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WireConnection {
    /// Connected up onto an adjacent block (`up`).
    Up = 0,
    /// Connected horizontally or down (`side`).
    Side = 1,
    /// Not connected (`none`).
    None = 2,
}

impl WireConnection {
    const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Up,
            1 => Self::Side,
            _ => Self::None,
        }
    }
}

/// Decoded `minecraft:redstone_wire` block state (`5567..=6862`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedstoneWireState {
    /// East connection.
    pub east: WireConnection,
    /// North connection.
    pub north: WireConnection,
    /// Signal power (`0..=15`).
    pub power: u8,
    /// South connection.
    pub south: WireConnection,
    /// West connection.
    pub west: WireConnection,
}

impl RedstoneWireState {
    /// Decodes a `minecraft:redstone_wire` state ID using `regs`.
    #[must_use]
    pub fn from_state_id_with(state: u16, regs: &Version26_3Registries) -> Option<Self> {
        let min = regs.blocks.redstone_wire.min_state;
        let max = regs.blocks.redstone_wire.max_state;
        if state < min || state > max {
            return None;
        }
        if let Some(power) = regs
            .state_property(state, "power")
            .and_then(|power| power.parse::<u8>().ok())
        {
            return Some(Self {
                east: wire_connection_from_name(regs.state_property(state, "east")),
                north: wire_connection_from_name(regs.state_property(state, "north")),
                power,
                south: wire_connection_from_name(regs.state_property(state, "south")),
                west: wire_connection_from_name(regs.state_property(state, "west")),
            });
        }
        // Legacy packages without a property table: keep the historical layout.
        let mut idx = state - min;
        let west = WireConnection::from_u8((idx % 3) as u8);
        idx /= 3;
        let south = WireConnection::from_u8((idx % 3) as u8);
        idx /= 3;
        let power = (idx % 16) as u8;
        idx /= 16;
        let north = WireConnection::from_u8((idx % 3) as u8);
        idx /= 3;
        let east = WireConnection::from_u8((idx % 3) as u8);
        Some(Self {
            east,
            north,
            power,
            south,
            west,
        })
    }

    /// Encodes back into a `minecraft:redstone_wire` state ID using `regs`.
    #[must_use]
    pub fn to_state_id_with(self, regs: &Version26_3Registries) -> u16 {
        let p = self.power.min(15);
        let power = p.to_string();
        if let Some(state) = regs.state_with_properties(
            regs.blocks.redstone_wire.default_state,
            &[
                ("east", wire_connection_name(self.east)),
                ("north", wire_connection_name(self.north)),
                ("power", power.as_str()),
                ("south", wire_connection_name(self.south)),
                ("west", wire_connection_name(self.west)),
            ],
        ) {
            return state;
        }
        regs.blocks.redstone_wire.min_state
            + (self.east as u16) * 432
            + (self.north as u16) * 144
            + u16::from(p) * 9
            + (self.south as u16) * 3
            + (self.west as u16)
    }
}

fn wire_connection_from_name(value: Option<&str>) -> WireConnection {
    match value {
        Some("up") => WireConnection::Up,
        Some("side") => WireConnection::Side,
        _ => WireConnection::None,
    }
}

const fn wire_connection_name(connection: WireConnection) -> &'static str {
    match connection {
        WireConnection::Up => "up",
        WireConnection::Side => "side",
        WireConnection::None => "none",
    }
}

pub(crate) fn piston_info_with(
    state: u16,
    regs: &Version26_3Registries,
) -> Option<(bool, bool, usize)> {
    let block = regs.block_by_state(state)?;
    let sticky = match block.name.as_str() {
        "minecraft:sticky_piston" => true,
        "minecraft:piston" => false,
        _ => return None,
    };
    let rel = usize::from(state - block.min_state);
    let extended = regs
        .state_property(state, "extended")
        .map_or(rel < 6, |extended| extended == "true");
    let facing_idx = regs
        .state_property(state, "facing")
        .map_or(rel % 6, |facing| match facing {
            "north" => 0,
            "east" => 1,
            "south" => 2,
            "west" => 3,
            "up" => 4,
            _ => 5,
        });
    Some((sticky, extended, facing_idx))
}

const fn piston_facing_offset(facing_idx: usize) -> (i32, i32, i32) {
    match facing_idx {
        0 => (0, 0, -1), // north
        1 => (1, 0, 0),  // east
        2 => (0, 0, 1),  // south
        3 => (-1, 0, 0), // west
        4 => (0, 1, 0),  // up
        _ => (0, -1, 0), // down
    }
}

fn is_piston_immovable_with(state: u16, regs: &Version26_3Registries) -> bool {
    if state == 0 {
        return false;
    }
    if let Some((_, extended, _)) = piston_info_with(state, regs) {
        return extended;
    }
    matches!(
        regs.block_by_state(state).map(|b| b.name).as_deref(),
        Some(
            "minecraft:bedrock"
                | "minecraft:obsidian"
                | "minecraft:crying_obsidian"
                | "minecraft:reinforced_deepslate"
                | "minecraft:barrier"
                | "minecraft:piston_head"
                | "minecraft:chest"
                | "minecraft:trapped_chest"
                | "minecraft:barrel"
                | "minecraft:furnace"
                | "minecraft:hopper"
                | "minecraft:dispenser"
                | "minecraft:dropper"
        )
    )
}

pub(crate) fn piston_partner_pos(
    state: u16,
    x: i32,
    y: i32,
    z: i32,
    regs: &Version26_3Registries,
) -> Option<(i32, i32, i32)> {
    if let Some((_, extended, facing_idx)) = piston_info_with(state, regs) {
        if !extended {
            return None;
        }
        let (dx, dy, dz) = piston_facing_offset(facing_idx);
        return Some((x + dx, y + dy, z + dz));
    }
    let block = regs.block_by_state(state)?;
    if block.name == "minecraft:piston_head" {
        let facing_idx = usize::from((state - block.min_state) / 4);
        let (dx, dy, dz) = piston_facing_offset(facing_idx);
        return Some((x - dx, y - dy, z - dz));
    }
    None
}

fn is_piston_replaceable_with(state: u16, regs: &Version26_3Registries) -> bool {
    if state == 0 || regs.is_fluid_state(state) {
        return true;
    }
    matches!(
        regs.block_by_state(state).map(|b| b.name).as_deref(),
        Some(
            "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:large_fern"
                | "minecraft:dead_bush"
                | "minecraft:snow"
                | "minecraft:fire"
                | "minecraft:soul_fire"
        )
    )
}

fn is_solid_conductor_with(state: u16, regs: &Version26_3Registries) -> bool {
    state != 0
        && !regs.is_air_state(state)
        && !regs.is_fluid_state(state)
        && !is_redstone_wire_with(state, regs)
        && piston_info_with(state, regs).is_none()
        && !is_power_source_with(state, regs)
        && repeater_info_with(state, regs).is_none()
}

pub(super) fn is_block_strongly_powered_at(
    world: &mut WorldState,
    dim: DimensionId,
    bx: i32,
    by: i32,
    bz: i32,
    regs: &Version26_3Registries,
) -> bool {
    is_block_strongly_powered_excluding(world, dim, bx, by, bz, None, regs)
}

/// As [`is_block_strongly_powered_at`], ignoring one neighbour cell. Used
/// for redstone-torch inversion: a lit torch must not count as strongly
/// powering its own support block (that feedback would stick it unlit).
pub(super) fn is_block_strongly_powered_excluding(
    world: &mut WorldState,
    dim: DimensionId,
    bx: i32,
    by: i32,
    bz: i32,
    exclude: Option<(i32, i32, i32)>,
    regs: &Version26_3Registries,
) -> bool {
    let blk = world.get_block_in(dim, bx, by, bz);
    if !is_solid_conductor_with(blk, regs) {
        return false;
    }
    if exclude != Some((bx, by + 1, bz))
        && by < MAX_WORLD_Y_MINUS_1
        && RedstoneWireState::from_state_id_with(world.get_block_in(dim, bx, by + 1, bz), regs)
            .is_some_and(|w| w.power > 0)
    {
        return true;
    }
    for (ox, oy, oz) in [
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ] {
        let ny = by + oy;
        if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&ny) {
            continue;
        }
        if exclude == Some((bx + ox, ny, bz + oz)) {
            continue;
        }
        let ns = world.get_block_in(dim, bx + ox, ny, bz + oz);
        if powers_neighbor_with(ns, -ox, -oy, -oz, regs) {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn is_piston_powered_at(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    dx: i32,
    dy: i32,
    dz: i32,
    regs: &Version26_3Registries,
) -> bool {
    let check_pos = |world: &mut WorldState, px: i32, py: i32, pz: i32, is_above: bool| -> bool {
        for (ox, oy, oz) in [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ] {
            if !is_above && (ox, oy, oz) == (dx, dy, dz) {
                continue;
            }
            if is_above && (ox, oy, oz) == (0, -1, 0) {
                continue;
            }
            let ny = py + oy;
            if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&ny) {
                continue;
            }
            let nx = px + ox;
            let nz = pz + oz;
            let ns = world.get_block_in(dim, nx, ny, nz);
            if powers_neighbor_with(ns, -ox, -oy, -oz, regs)
                || RedstoneWireState::from_state_id_with(ns, regs).is_some_and(|w| w.power > 0)
                || (!is_above && is_block_strongly_powered_at(world, dim, nx, ny, nz, regs))
            {
                return true;
            }
        }
        false
    };

    check_pos(world, x, y, z, false)
        || (y < MAX_WORLD_Y_MINUS_1 && check_pos(world, x, y + 1, z, true))
}

/// Maps the legacy horizontal index (`north=0, south=1, west=2, east=3`) to
/// the property value used by Minecraft block states.
fn nswe_name(index: u16) -> &'static str {
    match index {
        0 => "north",
        1 => "south",
        2 => "west",
        _ => "east",
    }
}

/// Maps the legacy six-way index (`north=0, east=1, south=2, west=3, up=4, down=5`)
/// to the property value used by Minecraft block states.
fn sixway_name(index: u16) -> &'static str {
    match index {
        0 => "north",
        1 => "east",
        2 => "south",
        3 => "west",
        4 => "up",
        _ => "down",
    }
}

/// Computes the oriented block state ID using `regs` when a player places `raw_state`.
pub(crate) fn orient_block_on_place_with(
    raw_state: u16,
    yaw: f32,
    pitch: f32,
    face: i32,
    cursor_y: f32,
    regs: &Version26_3Registries,
) -> u16 {
    if is_redstone_wire_with(raw_state, regs) {
        return regs.blocks.redstone_wire.default_state;
    }
    let Some(block) = regs.block_by_state(raw_state) else {
        return raw_state;
    };

    // Player horizontal look direction: north=0, south=1, west=2, east=3
    let y = yaw.rem_euclid(360.0);
    let player_nswe: u16 = if !(45.0..315.0).contains(&y) {
        1 // south (+Z)
    } else if y < 135.0 {
        2 // west (-X)
    } else if y < 225.0 {
        0 // north (-Z)
    } else {
        3 // east (+X)
    };
    let opposite_nswe: u16 = match player_nswe {
        0 => 1,
        1 => 0,
        2 => 3,
        _ => 2,
    };

    // 6-way direction: north=0, east=1, south=2, west=3, up=4, down=5
    let player_6way: u16 = if pitch > 45.0 {
        5 // down
    } else if pitch < -45.0 {
        4 // up
    } else {
        match player_nswe {
            0 => 0,
            3 => 1,
            1 => 2,
            _ => 3,
        }
    };
    let opposite_6way: u16 = match player_6way {
        0 => 2,
        1 => 3,
        2 => 0,
        3 => 1,
        4 => 5,
        _ => 4,
    };

    let name = block.name.as_str();
    let min = block.min_state;

    // Property-driven orientation. When the version package ships a property
    // table we address states by property name instead of arithmetic offsets;
    // otherwise we fall through to the legacy offset logic below.
    let top = face == 0 || (face >= 2 && cursor_y > 0.5);
    let horizontal = nswe_name(player_nswe);
    let opposite = nswe_name(opposite_nswe);
    let mut props: Vec<(&str, &str)> = Vec::new();
    if regs.state_property(raw_state, "axis").is_some() {
        props.push((
            "axis",
            match face {
                0 | 1 => "y",
                2 | 3 => "z",
                _ => "x",
            },
        ));
    }
    if name.ends_with("_slab") {
        props.push(("type", if top { "top" } else { "bottom" }));
        props.push(("waterlogged", "false"));
    } else if name.ends_with("_stairs") {
        props.push(("facing", horizontal));
        props.push(("half", if top { "top" } else { "bottom" }));
        props.push(("shape", "straight"));
        props.push(("waterlogged", "false"));
    } else if name.ends_with("_trapdoor") {
        props.push(("facing", opposite));
        props.push(("half", if top { "top" } else { "bottom" }));
        props.push(("open", "false"));
        props.push(("powered", "false"));
        props.push(("waterlogged", "false"));
    } else if name.ends_with("_door") {
        props.push(("facing", horizontal));
        props.push(("half", "lower"));
        props.push(("hinge", "left"));
        props.push(("open", "false"));
        props.push(("powered", "false"));
    } else if name.ends_with("_fence_gate") {
        props.push(("facing", horizontal));
        props.push(("open", "false"));
        props.push(("powered", "false"));
        props.push(("in_wall", "false"));
    } else if name == "minecraft:chest" || name == "minecraft:trapped_chest" {
        props.push(("facing", opposite));
        props.push(("type", "single"));
        props.push(("waterlogged", "false"));
    } else if matches!(
        name,
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker"
    ) {
        props.push(("facing", opposite));
        props.push(("lit", "false"));
    } else if name == "minecraft:piston" || name == "minecraft:sticky_piston" {
        props.push(("facing", sixway_name(opposite_6way)));
        props.push(("extended", "false"));
    } else if name == "minecraft:dispenser" || name == "minecraft:dropper" {
        props.push(("facing", sixway_name(opposite_6way)));
        props.push(("triggered", "false"));
    } else if name == "minecraft:observer" {
        props.push(("facing", sixway_name(player_6way)));
        props.push(("powered", "false"));
    } else if name == "minecraft:repeater" {
        props.push(("facing", opposite));
        props.push(("delay", "1"));
        props.push(("locked", "false"));
        props.push(("powered", "false"));
    } else if name == "minecraft:comparator" {
        props.push(("facing", opposite));
        props.push(("mode", "compare"));
        props.push(("powered", "false"));
    } else if name == "minecraft:lever" || name.ends_with("_button") {
        props.push((
            "face",
            match face {
                0 => "ceiling",
                1 => "floor",
                2..=5 => "wall",
                _ => "floor",
            },
        ));
        props.push((
            "facing",
            if (2..=5).contains(&face) {
                nswe_name((face - 2) as u16)
            } else {
                opposite
            },
        ));
        props.push(("powered", "false"));
    }
    if !props.is_empty()
        && let Some(oriented) = regs.state_with_properties(raw_state, &props)
    {
        return oriented;
    }

    // Wall torches when placed on a horizontal face (2..=5)
    if (2..=5).contains(&face) {
        let wall_facing = (face - 2) as u16; // 2->0(north), 3->1(south), 4->2(west), 5->3(east)
        match name {
            "minecraft:torch" => {
                if let Some(wb) = regs.block_by_name("minecraft:wall_torch") {
                    return regs
                        .state_with_properties(
                            wb.default_state,
                            &[("facing", nswe_name(wall_facing))],
                        )
                        .unwrap_or(wb.min_state + wall_facing);
                }
            }
            "minecraft:soul_torch" => {
                if let Some(wb) = regs.block_by_name("minecraft:soul_wall_torch") {
                    return regs
                        .state_with_properties(
                            wb.default_state,
                            &[("facing", nswe_name(wall_facing))],
                        )
                        .unwrap_or(wb.min_state + wall_facing);
                }
            }
            "minecraft:redstone_torch" => {
                if let Some(wb) = regs.block_by_name("minecraft:redstone_wall_torch") {
                    return regs
                        .state_with_properties(
                            wb.default_state,
                            &[("facing", nswe_name(wall_facing)), ("lit", "true")],
                        )
                        .unwrap_or(wb.min_state + wall_facing * 2); // lit=true (+0)
                }
            }
            "minecraft:copper_torch" => {
                if let Some(wb) = regs.block_by_name("minecraft:copper_wall_torch") {
                    return regs
                        .state_with_properties(
                            wb.default_state,
                            &[("facing", nswe_name(wall_facing))],
                        )
                        .unwrap_or(wb.min_state + wall_facing);
                }
            }
            _ => {}
        }
    }

    if name.ends_with("_slab") && block.max_state - block.min_state == 5 {
        let top = face == 0 || (face >= 2 && cursor_y > 0.5);
        // type(top=0, bottom=1, double=2), waterlogged(true=0, false=1)
        return min + if top { 1 } else { 3 };
    }
    if block.max_state - block.min_state == 2
        && (name.ends_with("_log")
            || name.ends_with("_wood")
            || name.ends_with("_stem")
            || name.ends_with("_hyphae")
            || matches!(
                name,
                "minecraft:hay_block"
                    | "minecraft:basalt"
                    | "minecraft:polished_basalt"
                    | "minecraft:bone_block"
                    | "minecraft:quartz_pillar"
                    | "minecraft:purpur_pillar"
                    | "minecraft:deepslate"
                    | "minecraft:muddy_mangrove_roots"
            ))
    {
        // axis: x=0, y=1, z=2
        let axis = match face {
            2 | 3 => 2,
            4 | 5 => 0,
            _ => 1,
        };
        return min + axis;
    }

    if name.ends_with("_stairs") {
        let top = face == 0 || (face >= 2 && cursor_y > 0.5);
        let half = if top { 0 } else { 1 };
        return min + player_nswe * 20 + half * 10 + 1;
    }
    if name.ends_with("_trapdoor") {
        let top = face == 0 || (face >= 2 && cursor_y > 0.5);
        let half = if top { 0 } else { 1 };
        return min + opposite_nswe * 16 + half * 8 + 4 + 2 + 1;
    }
    if name.ends_with("_door") {
        return min + player_nswe * 16 + 8 + 2 + 1;
    }
    if name.ends_with("_fence_gate") {
        return min + player_nswe * 8 + 4 + 2 + 1;
    }
    if name == "minecraft:chest" || name == "minecraft:trapped_chest" {
        return min + opposite_nswe * 6 + 1;
    }
    if name == "minecraft:furnace"
        || name == "minecraft:blast_furnace"
        || name == "minecraft:smoker"
    {
        return min + opposite_nswe * 2 + 1;
    }
    if name == "minecraft:piston" || name == "minecraft:sticky_piston" {
        return min + 6 + opposite_6way;
    }
    if name == "minecraft:dispenser" || name == "minecraft:dropper" {
        return min + opposite_6way * 2 + 1;
    }
    if name == "minecraft:observer" {
        return min + player_6way * 2 + 1;
    }
    if name == "minecraft:repeater" {
        return min + opposite_nswe * 4 + 2 + 1;
    }
    if name == "minecraft:comparator" {
        return min + opposite_nswe * 4 + 1;
    }
    if name == "minecraft:lever" || name.ends_with("_button") {
        let (attach_face, facing) = match face {
            0 => (2u16, player_nswe),           // ceiling
            1 => (0u16, player_nswe),           // floor
            2..=5 => (1u16, (face - 2) as u16), // wall
            _ => (0u16, player_nswe),
        };
        return min + attach_face * 8 + facing * 2 + 1;
    }

    raw_state
}

pub(crate) fn is_redstone_wire_with(state: u16, regs: &Version26_3Registries) -> bool {
    (regs.blocks.redstone_wire.min_state..=regs.blocks.redstone_wire.max_state).contains(&state)
}

// Only blocks with verified floor-only placement are handled here. Blocks
// attached to walls or with block entities need their own orientation logic.
pub(super) fn wall_torch_support_offset_and_item_with(
    state: u16,
    regs: &Version26_3Registries,
) -> Option<((i32, i32, i32), i32)> {
    let block = regs.block_by_state(state)?;
    let (facing_idx, drop_name) = match block.name.as_str() {
        "minecraft:wall_torch" => (state.checked_sub(block.min_state)?, "minecraft:torch"),
        "minecraft:soul_wall_torch" => {
            (state.checked_sub(block.min_state)?, "minecraft:soul_torch")
        }
        "minecraft:redstone_wall_torch" => (
            state.checked_sub(block.min_state)? / 2,
            "minecraft:redstone_torch",
        ),
        _ => return None,
    };
    let offset = match facing_idx {
        0 => (0, 0, 1),  // facing north -> attached to south
        1 => (0, 0, -1), // facing south -> attached to north
        2 => (1, 0, 0),  // facing west -> attached to east
        3 => (-1, 0, 0), // facing east -> attached to west
        _ => return None,
    };
    let item_id = regs.item_by_name(drop_name)?;
    Some((offset, item_id))
}

pub(crate) fn floor_dependent_item_with(state: u16, regs: &Version26_3Registries) -> Option<i32> {
    let block = regs.block_by_state(state)?;
    let name = block.name.as_str();
    if matches!(
        name,
        "minecraft:torch"
            | "minecraft:soul_torch"
            | "minecraft:redstone_torch"
            | "minecraft:rail"
            | "minecraft:powered_rail"
            | "minecraft:detector_rail"
            | "minecraft:activator_rail"
    ) || name.ends_with("_pressure_plate")
    {
        regs.item_by_name(name)
    } else {
        None
    }
}

pub(crate) fn supports_redstone_with(state: u16, regs: &Version26_3Registries) -> bool {
    crate::world::physics::block_collision_boxes_with(state, regs.provider().as_ref())
        .into_iter()
        .flatten()
        .any(|shape| {
            shape.min_x <= 0.0
                && shape.min_z <= 0.0
                && shape.max_x >= 1.0
                && shape.max_z >= 1.0
                && shape.max_y >= 1.0
        })
}

fn is_button_with(state: u16, regs: &Version26_3Registries) -> bool {
    regs.block_by_state(state)
        .is_some_and(|b| b.name.ends_with("_button"))
}

pub(super) fn button_is_powered_with(state: u16, regs: &Version26_3Registries) -> Option<bool> {
    let block = regs.block_by_state(state)?;
    if !block.name.ends_with("_button") {
        return None;
    }
    if let Some(powered) = regs.state_property(state, "powered") {
        return Some(powered == "true");
    }
    Some((state - block.min_state).is_multiple_of(2))
}

pub(super) fn button_toggle_state_with(state: u16, regs: &Version26_3Registries) -> Option<u16> {
    let block = regs.block_by_state(state)?;
    if !block.name.ends_with("_button") {
        return None;
    }
    let powered = button_is_powered_with(state, regs)?;
    if let Some(toggled) = regs.state_with_properties(
        state,
        &[("powered", if powered { "false" } else { "true" })],
    ) {
        return Some(toggled);
    }
    let rel = state - block.min_state;
    Some(if rel.is_multiple_of(2) {
        state + 1
    } else {
        state - 1
    })
}

fn lever_is_powered_with(state: u16, regs: &Version26_3Registries) -> Option<bool> {
    if !(regs.blocks.lever.min_state..=regs.blocks.lever.max_state).contains(&state) {
        return None;
    }
    if let Some(powered) = regs.state_property(state, "powered") {
        return Some(powered == "true");
    }
    Some((state - regs.blocks.lever.min_state).is_multiple_of(2))
}

fn lever_toggle_state_with(state: u16, regs: &Version26_3Registries) -> Option<u16> {
    if !(regs.blocks.lever.min_state..=regs.blocks.lever.max_state).contains(&state) {
        return None;
    }
    let powered = lever_is_powered_with(state, regs)?;
    if let Some(toggled) = regs.state_with_properties(
        state,
        &[("powered", if powered { "false" } else { "true" })],
    ) {
        return Some(toggled);
    }
    let offset = state - regs.blocks.lever.min_state;
    Some(regs.blocks.lever.min_state + (offset ^ 1))
}

pub(super) fn repeater_info_with(
    state: u16,
    regs: &Version26_3Registries,
) -> Option<(u8, usize, bool, bool)> {
    // minecraft:repeater: 64 states starting at regs.blocks.repeater.min_state
    // properties: delay(1..=4, step 16), facing(north=0,south=1,west=2,east=3, step 4),
    // locked(true=0,false=1, step 2), powered(true=0,false=1, step 1)
    let repeater = regs.block_by_name("minecraft:repeater")?;
    let min = repeater.min_state;
    let max = repeater.max_state;
    if !(min..=max).contains(&state) {
        return None;
    }
    if let (Some(delay), Some(facing), Some(locked), Some(powered)) = (
        regs.state_property(state, "delay"),
        regs.state_property(state, "facing"),
        regs.state_property(state, "locked"),
        regs.state_property(state, "powered"),
    ) {
        let delay = delay.parse::<u8>().ok()?;
        let facing = match facing {
            "north" => 0,
            "south" => 1,
            "west" => 2,
            "east" => 3,
            _ => return None,
        };
        return Some((delay, facing, locked == "true", powered == "true"));
    }
    let rel = state - min;
    let delay = ((rel / 16) + 1) as u8;
    let facing = ((rel % 16) / 4) as usize;
    let locked = ((rel % 4) / 2) == 0;
    let powered = rel.is_multiple_of(2);
    Some((delay, facing, locked, powered))
}

pub(super) fn repeater_front_dir(facing: usize) -> (i32, i32) {
    // In Minecraft blockstates, repeater `facing` is the input (back) side; output (front) is opposite.
    match facing {
        0 => (0, 1),  // facing=north -> outputs south
        1 => (0, -1), // facing=south -> outputs north
        2 => (1, 0),  // facing=west -> outputs east
        _ => (-1, 0), // facing=east -> outputs west
    }
}

pub(super) fn repeater_back_dir(facing: usize) -> (i32, i32) {
    let (fx, fz) = repeater_front_dir(facing);
    (-fx, -fz)
}

/// Decoded comparator state: `(facing_nswe, subtract_mode, powered)`.
/// Facing uses the repeater convention (`0`=north input side, output opposite).
pub(super) fn comparator_info_with(
    state: u16,
    regs: &Version26_3Registries,
) -> Option<(usize, bool, bool)> {
    let comp = regs.block_by_name("minecraft:comparator")?;
    if !(comp.min_state..=comp.max_state).contains(&state) {
        return None;
    }
    if let (Some(facing), Some(mode), Some(powered)) = (
        regs.state_property(state, "facing"),
        regs.state_property(state, "mode"),
        regs.state_property(state, "powered"),
    ) {
        let facing = match facing {
            "north" => 0,
            "south" => 1,
            "west" => 2,
            "east" => 3,
            _ => return None,
        };
        return Some((facing, mode == "subtract", powered == "true"));
    }
    let rel = state - comp.min_state;
    let facing = (rel / 4) as usize;
    let subtract = (rel % 4) / 2 == 1;
    let powered = rel.is_multiple_of(2);
    Some((facing, subtract, powered))
}

fn comparator_with_powered(state: u16, regs: &Version26_3Registries, powered: bool) -> u16 {
    if let Some(next) = regs.state_with_properties(
        state,
        &[("powered", if powered { "true" } else { "false" })],
    ) {
        return next;
    }
    let Some(comp) = regs.block_by_name("minecraft:comparator") else {
        return state;
    };
    let rel = state - comp.min_state;
    if rel.is_multiple_of(2) == powered {
        state
    } else {
        comp.min_state + (rel ^ 1)
    }
}

/// Decoded observer state: `(facing_sixway, powered)` (sixway index as in
/// `piston_facing_offset`: north/east/south/west/up/down).
pub(super) fn observer_info_with(
    state: u16,
    regs: &Version26_3Registries,
) -> Option<(usize, bool)> {
    let block = regs.block_by_name("minecraft:observer")?;
    if !(block.min_state..=block.max_state).contains(&state) {
        return None;
    }
    if let (Some(facing), Some(powered)) = (
        regs.state_property(state, "facing"),
        regs.state_property(state, "powered"),
    ) {
        let facing = match facing {
            "north" => 0,
            "east" => 1,
            "south" => 2,
            "west" => 3,
            "up" => 4,
            "down" => 5,
            _ => return None,
        };
        return Some((facing, powered == "true"));
    }
    let rel = state - block.min_state;
    Some(((rel / 2) as usize, rel.is_multiple_of(2)))
}

/// Offset of the cell an observer watches (its facing direction).
pub(super) fn observer_front_offset(facing: usize) -> (i32, i32, i32) {
    piston_facing_offset(facing)
}

fn observer_with_powered(state: u16, regs: &Version26_3Registries, powered: bool) -> u16 {
    if let Some(next) = regs.state_with_properties(
        state,
        &[("powered", if powered { "true" } else { "false" })],
    ) {
        return next;
    }
    let Some(block) = regs.block_by_name("minecraft:observer") else {
        return state;
    };
    let rel = state - block.min_state;
    if rel.is_multiple_of(2) == powered {
        state
    } else {
        block.min_state + (rel ^ 1)
    }
}

/// Whether `state` is a (floor or wall) redstone torch.
pub(super) fn is_redstone_torch_with(state: u16, regs: &Version26_3Registries) -> bool {
    matches!(
        regs.block_by_state(state).map(|b| b.name).as_deref(),
        Some("minecraft:redstone_torch" | "minecraft:redstone_wall_torch")
    )
}

/// Lit state of a redstone torch (`None` for non-torches).
pub(super) fn redstone_torch_lit_with(state: u16, regs: &Version26_3Registries) -> Option<bool> {
    let block = regs.block_by_state(state)?;
    if !matches!(
        block.name.as_str(),
        "minecraft:redstone_torch" | "minecraft:redstone_wall_torch"
    ) {
        return None;
    }
    if let Some(lit) = regs.state_property(state, "lit") {
        return Some(lit == "true");
    }
    Some((state - block.min_state).is_multiple_of(2))
}

fn redstone_torch_with_lit(state: u16, regs: &Version26_3Registries, lit: bool) -> u16 {
    if let Some(next) =
        regs.state_with_properties(state, &[("lit", if lit { "true" } else { "false" })])
    {
        return next;
    }
    let Some(block) = regs.block_by_state(state) else {
        return state;
    };
    let rel = state - block.min_state;
    block.min_state + ((rel & !1) | u16::from(!lit))
}

/// Signal a comparator reads at a back/side cell: wire power, a strongly
/// powered solid block (15), or a direct power source (15). Container
/// inventories are not reachable from `WorldSim` (they live in the
/// `ContainerStore` owned by `ServerState`), so containers currently read
/// as empty via `mechanics::container_comparator_signal` — TODO(plumbing).
#[allow(clippy::too_many_arguments)]
fn comparator_input_signal_at(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    toward_x: i32,
    toward_z: i32,
    regs: &Version26_3Registries,
) -> u8 {
    if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&y) {
        return 0;
    }
    let state = world.get_block_in(dim, x, y, z);
    if let Some(wire) = RedstoneWireState::from_state_id_with(state, regs) {
        return wire.power;
    }
    let name = regs.block_by_state(state).map(|b| b.name);
    if matches!(
        name.as_deref(),
        Some(
            "minecraft:chest"
                | "minecraft:trapped_chest"
                | "minecraft:barrel"
                | "minecraft:furnace"
                | "minecraft:blast_furnace"
                | "minecraft:smoker"
                | "minecraft:hopper"
                | "minecraft:dropper"
                | "minecraft:dispenser"
                | "minecraft:brewing_stand"
                | "minecraft:crafter"
        )
    ) {
        return super::mechanics::container_comparator_signal(0.0, false);
    }
    if is_block_strongly_powered_at(world, dim, x, y, z, regs)
        || powers_neighbor_with(state, toward_x, 0, toward_z, regs)
    {
        return 15;
    }
    0
}

/// Comparator output level (`0..=15`) at `(x, y, z)`: back input evaluated
/// against the maximum side input in compare/subtract mode via the shared
/// `mechanics::evaluate_comparator` helper.
pub(super) fn comparator_output_at(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    regs: &Version26_3Registries,
) -> u8 {
    let state = world.get_block_in(dim, x, y, z);
    let Some((facing, subtract, _)) = comparator_info_with(state, regs) else {
        return 0;
    };
    let (bdx, bdz) = repeater_back_dir(facing);
    let back = comparator_input_signal_at(world, dim, x + bdx, y, z + bdz, -bdx, -bdz, regs);
    let (fdx, fdz) = repeater_front_dir(facing);
    let side_max = [(fdz, -fdx), (-fdz, fdx)]
        .iter()
        .map(|&(sx, sz)| comparator_input_signal_at(world, dim, x + sx, y, z + sz, -sx, -sz, regs))
        .max()
        .unwrap_or(0);
    super::mechanics::evaluate_comparator(
        back,
        side_max,
        if subtract {
            super::mechanics::ComparatorMode::Subtract
        } else {
            super::mechanics::ComparatorMode::Compare
        },
    )
}

/// Replaces the powered/locked bits of a repeater state (property-driven
/// when available, legacy bit layout otherwise).
pub(super) fn repeater_with_state(
    state: u16,
    regs: &Version26_3Registries,
    powered: Option<bool>,
    locked: Option<bool>,
) -> u16 {
    let mut props: Vec<(&str, &str)> = Vec::new();
    if let Some(p) = powered {
        props.push(("powered", if p { "true" } else { "false" }));
    }
    if let Some(l) = locked {
        props.push(("locked", if l { "true" } else { "false" }));
    }
    if !props.is_empty()
        && let Some(next) = regs.state_with_properties(state, &props)
    {
        return next;
    }
    let Some(repeater) = regs.block_by_name("minecraft:repeater") else {
        return state;
    };
    let mut rel = state - repeater.min_state;
    if let Some(p) = powered {
        let digit = rel % 2;
        let want = u16::from(!p);
        rel = rel - digit + want;
    }
    if let Some(l) = locked {
        let digit = (rel / 2) % 2;
        let want = u16::from(!l);
        rel = rel - digit * 2 + want * 2;
    }
    repeater.min_state + rel
}

/// Whether a repeater at `(x, y, z)` is side-locked right now (either side
/// cell strongly powered / powered by a source / carrying wire power).
pub(super) fn repeater_side_locked_at(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    facing: usize,
    regs: &Version26_3Registries,
) -> bool {
    let (fx, fz) = repeater_front_dir(facing);
    for (sx, sz) in [(fz, -fx), (-fz, fx)] {
        let (px, pz) = (x + sx, z + sz);
        let side_state = world.get_block_in(dim, px, y, pz);
        if RedstoneWireState::from_state_id_with(side_state, regs).is_some_and(|w| w.power > 0)
            || powers_neighbor_with(side_state, -sx, 0, -sz, regs)
            || is_block_strongly_powered_at(world, dim, px, y, pz, regs)
        {
            return true;
        }
    }
    false
}

pub(super) fn powers_neighbor_with(
    state: u16,
    dx: i32,
    dy: i32,
    dz: i32,
    regs: &Version26_3Registries,
) -> bool {
    if is_power_source_with(state, regs) {
        return true;
    }
    if let Some((_, facing, _, powered)) = repeater_info_with(state, regs) {
        return powered && dy == 0 && repeater_front_dir(facing) == (dx, dz);
    }
    if let Some((facing, powered)) = observer_info_with(state, regs) {
        if !powered {
            return false;
        }
        let (fx, fy, fz) = observer_front_offset(facing);
        return (dx, dy, dz) == (-fx, -fy, -fz);
    }
    if let Some((facing, _, powered)) = comparator_info_with(state, regs) {
        return powered && dy == 0 && repeater_front_dir(facing) == (dx, dz);
    }
    false
}

fn is_power_source_with(state: u16, regs: &Version26_3Registries) -> bool {
    if lever_is_powered_with(state, regs) == Some(true)
        || button_is_powered_with(state, regs) == Some(true)
        || redstone_torch_lit_with(state, regs) == Some(true)
    {
        return true;
    }
    matches!(
        regs.block_by_state(state).map(|b| b.name).as_deref(),
        Some("minecraft:redstone_block")
    )
}

fn is_redstone_connectable_with(state: u16, regs: &Version26_3Registries) -> bool {
    if is_redstone_wire_with(state, regs)
        || (regs.blocks.lever.min_state..=regs.blocks.lever.max_state).contains(&state)
        || state == regs.blocks.redstone_torch.default_state
    {
        return true;
    }
    matches!(
        regs.block_by_state(state).map(|b| b.name).as_deref(),
        Some(
            "minecraft:redstone_block"
                | "minecraft:redstone_wall_torch"
                | "minecraft:repeater"
                | "minecraft:comparator"
                | "minecraft:observer"
                | "minecraft:target"
        )
    )
}

fn is_solid_for_wire_with(state: u16, regs: &Version26_3Registries) -> bool {
    !regs.is_air_state(state) && !regs.is_fluid_state(state) && !is_redstone_wire_with(state, regs)
}

fn compute_wire_connections(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
) -> (
    WireConnection,
    WireConnection,
    WireConnection,
    WireConnection,
) {
    let regs = std::sync::Arc::clone(world.registries());
    let above_solid = is_solid_for_wire_with(world.get_block_in(dim, x, y + 1, z), &regs);
    let conn_dir = |world: &mut WorldState, dx: i32, dz: i32| -> WireConnection {
        let side_blk = world.get_block_in(dim, x + dx, y, z + dz);
        if is_redstone_connectable_with(side_blk, &regs) {
            return WireConnection::Side;
        }
        if !above_solid
            && is_solid_for_wire_with(side_blk, &regs)
            && is_redstone_wire_with(world.get_block_in(dim, x + dx, y + 1, z + dz), &regs)
        {
            return WireConnection::Up;
        }
        if !is_solid_for_wire_with(side_blk, &regs)
            && is_redstone_wire_with(world.get_block_in(dim, x + dx, y - 1, z + dz), &regs)
        {
            return WireConnection::Side;
        }
        WireConnection::None
    };

    let mut north = conn_dir(world, 0, -1);
    let mut east = conn_dir(world, 1, 0);
    let mut south = conn_dir(world, 0, 1);
    let mut west = conn_dir(world, -1, 0);

    // Vanilla straight-line extension when connected on only one side
    let n_on = north != WireConnection::None;
    let e_on = east != WireConnection::None;
    let s_on = south != WireConnection::None;
    let w_on = west != WireConnection::None;
    if n_on && !e_on && !s_on && !w_on {
        south = WireConnection::Side;
    } else if s_on && !n_on && !e_on && !w_on {
        north = WireConnection::Side;
    } else if e_on && !n_on && !s_on && !w_on {
        west = WireConnection::Side;
    } else if w_on && !n_on && !e_on && !s_on {
        east = WireConnection::Side;
    }

    (east, north, south, west)
}

impl WorldSim {
    /// Recomputes a comparator's stored powered flag and propagates the
    /// result to the wire/block in front of it.
    pub fn refresh_comparator_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let state = world.get_block_in(dim, x, y, z);
        let Some((facing, _, powered)) = comparator_info_with(state, &regs) else {
            return Vec::new();
        };
        let want = comparator_output_at(world, dim, x, y, z, &regs) > 0;
        let mut updates = Vec::new();
        if want != powered {
            let next = comparator_with_powered(state, &regs, want);
            if next != state && world.set_block_in(dim, x, y, z, next) {
                updates.push((x, y, z, next));
            }
        }
        let (fx, fz) = repeater_front_dir(facing);
        updates.extend(self.update_redstone_around_in(world, dim, x + fx, y, z + fz));
        updates
    }

    /// Inverts a redstone torch based on the power of its support block and
    /// applies burnout (60 toggles/60 ticks locks it unlit for 60 ticks).
    /// With `propagate`, neighbours are recomputed after a state change.
    #[allow(clippy::too_many_arguments)]
    pub fn refresh_redstone_torch_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        cur_tick: u64,
        propagate: bool,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let state = world.get_block_in(dim, x, y, z);
        let Some(lit) = redstone_torch_lit_with(state, &regs) else {
            return Vec::new();
        };
        let (sx, sy, sz) = match wall_torch_support_offset_and_item_with(state, &regs) {
            Some(((dx, dy, dz), _)) => (x + dx, y + dy, z + dz),
            None => (x, y - 1, z),
        };
        let strongly_powered = sy >= MIN_WORLD_Y
            && is_block_strongly_powered_excluding(world, dim, sx, sy, sz, Some((x, y, z)), &regs);
        let effective = {
            let entry = self.torch_burnout.entry((dim, x, y, z)).or_default();
            let mut desired = !strongly_powered;
            if entry.is_burned_out(cur_tick) {
                desired = false;
            }
            if desired == lit {
                lit
            } else if entry.record_toggle(cur_tick) {
                false
            } else {
                desired
            }
        };
        let mut updates = Vec::new();
        if effective != lit {
            let next = redstone_torch_with_lit(state, &regs, effective);
            if next != state && world.set_block_in(dim, x, y, z, next) {
                updates.push((x, y, z, next));
            }
        }
        if propagate && !updates.is_empty() {
            updates.extend(self.update_redstone_around_in(world, dim, x, y, z));
        }
        updates
    }

    /// One observer tick: toggles the powered flag, schedules the 2-tick
    /// release after a pulse starts, and propagates power from the back.
    pub fn tick_observer_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        cur_tick: u64,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let state = world.get_block_in(dim, x, y, z);
        let Some((_, powered)) = observer_info_with(state, &regs) else {
            return Vec::new();
        };
        let next = observer_with_powered(state, &regs, !powered);
        let mut updates = Vec::new();
        if next != state && world.set_block_in(dim, x, y, z, next) {
            updates.push((x, y, z, next));
        }
        if !powered {
            self.push(ScheduledEntry {
                due_tick: cur_tick.saturating_add(2),
                dim,
                x,
                y,
                z,
                action: SimAction::ObserverTick,
            });
        }
        updates.extend(self.update_redstone_around_in(world, dim, x, y, z));
        updates
    }

    /// Toggles an isolated redstone wire between small dot (`none` on all sides) and large cross (`side` on all sides).
    pub fn toggle_redstone_wire_dot_cross_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<u16> {
        let regs = std::sync::Arc::clone(world.registries());
        let cur = world.get_block_in(dim, x, y, z);
        let wire = RedstoneWireState::from_state_id_with(cur, &regs)?;
        let auto_conn = compute_wire_connections(world, dim, x, y, z);
        if auto_conn
            != (
                WireConnection::None,
                WireConnection::None,
                WireConnection::None,
                WireConnection::None,
            )
        {
            return None;
        }
        let is_dot = wire.east == WireConnection::None
            && wire.north == WireConnection::None
            && wire.south == WireConnection::None
            && wire.west == WireConnection::None;
        let conn = if is_dot {
            WireConnection::Side
        } else {
            WireConnection::None
        };
        let next = RedstoneWireState {
            east: conn,
            north: conn,
            south: conn,
            west: conn,
            power: wire.power,
        }
        .to_state_id_with(&regs);
        if world.set_block_in(dim, x, y, z, next) {
            Some(next)
        } else {
            None
        }
    }

    /// Extends or retracts a piston at `(x, y, z)` in `dim` based on adjacent redstone power.
    pub fn update_piston_at_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let cur = world.get_block_in(dim, x, y, z);
        let Some((sticky, extended, facing_idx)) = piston_info_with(cur, &regs) else {
            return Vec::new();
        };
        let (dx, dy, dz) = piston_facing_offset(facing_idx);
        let powered = is_piston_powered_at(world, dim, x, y, z, dx, dy, dz, &regs);

        let mut updates = Vec::new();
        if powered && !extended {
            let mut chain = Vec::new();
            for step in 1..=13 {
                let cx = x + dx * step;
                let cy = y + dy * step;
                let cz = z + dz * step;
                if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&cy) {
                    return Vec::new();
                }
                let cs = world.get_block_in(dim, cx, cy, cz);
                if is_piston_replaceable_with(cs, &regs) {
                    break;
                }
                if is_piston_immovable_with(cs, &regs)
                    || chain.len() >= self.rules.piston_push_limit
                {
                    return Vec::new();
                }
                chain.push((cx, cy, cz, cs));
            }
            for &(cx, cy, cz, cs) in chain.iter().rev() {
                let tx = cx + dx;
                let ty = cy + dy;
                let tz = cz + dz;
                if world.set_block_in(dim, tx, ty, tz, cs) {
                    updates.push((tx, ty, tz, cs));
                }
            }
            let head_entry = regs.block_by_name("minecraft:piston_head");
            let head_base = head_entry.as_ref().map_or(2385, |b| b.min_state);
            let head_state = head_entry
                .as_ref()
                .and_then(|b| {
                    regs.state_with_properties(
                        b.default_state,
                        &[
                            ("facing", sixway_name(facing_idx as u16)),
                            ("short", "false"),
                            ("type", if sticky { "sticky" } else { "normal" }),
                        ],
                    )
                })
                .unwrap_or(head_base + (facing_idx as u16) * 4 + 2 + u16::from(sticky));
            let hx = x + dx;
            let hy = y + dy;
            let hz = z + dz;
            if (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&hy)
                && world.set_block_in(dim, hx, hy, hz, head_state)
            {
                updates.push((hx, hy, hz, head_state));
            }
            let ext_state = regs
                .state_with_properties(cur, &[("extended", "true")])
                .unwrap_or(cur - 6);
            if world.set_block_in(dim, x, y, z, ext_state) {
                updates.push((x, y, z, ext_state));
            }
        } else if !powered && extended {
            let hx = x + dx;
            let hy = y + dy;
            let hz = z + dz;
            let head_present = (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&hy)
                && regs
                    .block_by_state(world.get_block_in(dim, hx, hy, hz))
                    .is_some_and(|b| b.name == "minecraft:piston_head");
            if head_present && world.set_block_in(dim, hx, hy, hz, 0) {
                updates.push((hx, hy, hz, 0));
            }
            let ret_state = regs
                .state_with_properties(cur, &[("extended", "false")])
                .unwrap_or(cur + 6);
            if world.set_block_in(dim, x, y, z, ret_state) {
                updates.push((x, y, z, ret_state));
            }
            // Balanced (security fix): a sticky piston only pulls when its
            // head is present. Vanilla keeps the headless-piston behaviour.
            if sticky && (head_present || self.rules.headless_piston_exploit) {
                let px = x + dx * 2;
                let py = y + dy * 2;
                let pz = z + dz * 2;
                if (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&py) {
                    let pull_state = world.get_block_in(dim, px, py, pz);
                    if !is_piston_replaceable_with(pull_state, &regs)
                        && !is_piston_immovable_with(pull_state, &regs)
                        && world.set_block_in(dim, px, py, pz, 0)
                        && world.set_block_in(dim, hx, hy, hz, pull_state)
                    {
                        updates.push((px, py, pz, 0));
                        updates.push((hx, hy, hz, pull_state));
                    }
                }
            }
        }
        let tick = self.last_tick;
        for &(ux, uy, uz, _) in &updates {
            self.on_block_changed_in(world, dim, ux, uy, uz, tick);
        }
        // Propagate power if a piston moved a redstone block or wire.
        let mut extra_updates = Vec::new();
        for &(ux, uy, uz, ustate) in &updates {
            if is_power_source_with(ustate, &regs) || is_redstone_wire_with(ustate, &regs) {
                for (ox, oy, oz) in [
                    (1, 0, 0),
                    (-1, 0, 0),
                    (0, 1, 0),
                    (0, -1, 0),
                    (0, 0, 1),
                    (0, 0, -1),
                ] {
                    let ny = uy + oy;
                    if (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&ny) {
                        let nb = world.get_block_in(dim, ux + ox, ny, uz + oz);
                        if is_redstone_wire_with(nb, &regs) {
                            extra_updates
                                .extend(self.update_redstone_around_in(world, dim, ux, uy, uz));
                            break;
                        }
                    }
                }
            }
        }
        updates.extend(extra_updates);
        updates
    }

    /// Toggles a wooden door (both halves), trapdoor, or fence gate at `(x, y, z)` in `dim`.
    pub fn toggle_openable_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let cur = world.get_block_in(dim, x, y, z);
        let Some(block) = regs.block_by_state(cur) else {
            return Vec::new();
        };
        let name = block.name.as_str();
        let rel = cur - block.min_state;
        let toggle_open = |state: u16| -> Option<u16> {
            let open = regs.state_property(state, "open")?;
            regs.state_with_properties(
                state,
                &[("open", if open == "true" { "false" } else { "true" })],
            )
        };
        if name.ends_with("_trapdoor") && name != "minecraft:iron_trapdoor" {
            let next = toggle_open(cur).unwrap_or(block.min_state + (rel ^ 4));
            if world.set_block_in(dim, x, y, z, next) {
                return vec![(x, y, z, next)];
            }
        } else if name.ends_with("_fence_gate") {
            let next = toggle_open(cur).unwrap_or(block.min_state + (rel ^ 2));
            if world.set_block_in(dim, x, y, z, next) {
                return vec![(x, y, z, next)];
            }
        } else if name.ends_with("_door") && name != "minecraft:iron_door" {
            let next = toggle_open(cur).unwrap_or(block.min_state + (rel ^ 2));
            let mut updates = Vec::new();
            if world.set_block_in(dim, x, y, z, next) {
                updates.push((x, y, z, next));
            }
            let other_y = match regs.state_property(cur, "half") {
                Some("upper") => y - 1,
                Some("lower") => y + 1,
                _ => {
                    if (rel / 8).is_multiple_of(2) {
                        y - 1 // upper -> lower
                    } else {
                        y + 1 // lower -> upper
                    }
                }
            };
            if other_y >= MIN_WORLD_Y {
                let other_cur = world.get_block_in(dim, x, other_y, z);
                if let Some(other_block) = regs.block_by_state(other_cur)
                    && other_block.name == name
                {
                    let other_next = toggle_open(other_cur).unwrap_or(
                        other_block.min_state + ((other_cur - other_block.min_state) ^ 2),
                    );
                    if world.set_block_in(dim, x, other_y, z, other_next) {
                        updates.push((x, other_y, z, other_next));
                    }
                }
            }
            return updates;
        }
        Vec::new()
    }

    /// Presses a button at `(x, y, z)` in `dim`, scheduling its automatic release.
    pub fn press_button_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        cur_tick: u64,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let cur = world.get_block_in(dim, x, y, z);
        if !is_button_with(cur, &regs) || button_is_powered_with(cur, &regs) != Some(false) {
            return Vec::new();
        }
        let Some(on_state) = button_toggle_state_with(cur, &regs) else {
            return Vec::new();
        };
        if !world.set_block_in(dim, x, y, z, on_state) {
            return Vec::new();
        }
        let delay = regs
            .block_by_state(cur)
            .map(|b| {
                if b.name == "minecraft:stone_button"
                    || b.name == "minecraft:polished_blackstone_button"
                {
                    20
                } else {
                    30
                }
            })
            .unwrap_or(20);
        self.push(ScheduledEntry {
            due_tick: cur_tick.saturating_add(delay),
            dim,
            x,
            y,
            z,
            action: SimAction::ButtonRelease,
        });
        let mut updates = vec![(x, y, z, on_state)];
        updates.extend(self.update_redstone_around_in(world, dim, x, y, z));
        updates
    }

    /// Toggles a lever at `(x, y, z)` in `dim` and propagates redstone power through connected wire and lamps.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn toggle_lever_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let cur = world.get_block_in(dim, x, y, z);
        let Some(next_lever) = lever_toggle_state_with(cur, &regs) else {
            return Vec::new();
        };
        let mut updates = Vec::new();
        if world.set_block_in(dim, x, y, z, next_lever) {
            updates.push((x, y, z, next_lever));
        }
        updates.extend(self.update_redstone_around_in(world, dim, x, y, z));
        updates
    }

    /// Recalculates redstone wire connections, signal power (`0..=15`), and adjacent lamps
    /// around `(x, y, z)` in `dim`, bounded to `512` wires per update.
    pub fn update_redstone_around_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let lamp_off = regs.blocks.redstone_lamp.default_state;
        let lamp_on = regs.blocks.redstone_lamp.min_state;
        let mut wires = std::collections::HashSet::new();
        let mut lamps = std::collections::HashSet::new();
        let mut repeaters = std::collections::HashSet::new();
        let mut comparators = std::collections::HashSet::new();
        let mut torches = std::collections::HashSet::new();
        let mut explore = VecDeque::new();

        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let bx = x + dx;
                    let by = y + dy;
                    let bz = z + dz;
                    if by < MIN_WORLD_Y {
                        continue;
                    }
                    let blk = world.get_block_in(dim, bx, by, bz);
                    if is_redstone_wire_with(blk, &regs) && wires.insert((bx, by, bz)) {
                        explore.push_back((bx, by, bz));
                    } else if blk == lamp_off || blk == lamp_on {
                        lamps.insert((bx, by, bz));
                    } else if repeater_info_with(blk, &regs).is_some() {
                        repeaters.insert((bx, by, bz));
                    } else if comparator_info_with(blk, &regs).is_some() {
                        comparators.insert((bx, by, bz));
                    } else if is_redstone_torch_with(blk, &regs) {
                        torches.insert((bx, by, bz));
                    }
                }
            }
        }

        // Collect connected wire component (bounded to 512 wires)
        while let Some((wx, wy, wz)) = explore.pop_front() {
            if wires.len() >= 512 {
                break;
            }
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                for dy in [-1, 0, 1] {
                    let nx = wx + dx;
                    let ny = wy + dy;
                    let nz = wz + dz;
                    if ny < MIN_WORLD_Y {
                        continue;
                    }
                    let blk = world.get_block_in(dim, nx, ny, nz);
                    if is_redstone_wire_with(blk, &regs) && wires.insert((nx, ny, nz)) {
                        explore.push_back((nx, ny, nz));
                    } else if dy == 0 && (blk == lamp_off || blk == lamp_on) {
                        lamps.insert((nx, ny, nz));
                    } else if dy == 0 && repeater_info_with(blk, &regs).is_some() {
                        repeaters.insert((nx, ny, nz));
                    } else if dy == 0 && comparator_info_with(blk, &regs).is_some() {
                        comparators.insert((nx, ny, nz));
                    } else if dy == 0 && is_redstone_torch_with(blk, &regs) {
                        torches.insert((nx, ny, nz));
                    }
                }
            }
            for dy in [-1, 1] {
                let blk = world.get_block_in(dim, wx, wy + dy, wz);
                if blk == lamp_off || blk == lamp_on {
                    lamps.insert((wx, wy + dy, wz));
                }
            }
        }

        // Refresh comparators/torches before the power BFS so sources read
        // fresh states (torch inversion can change wire power immediately).
        let mut early_updates: Vec<(i32, i32, i32, u16)> = Vec::new();
        for &(cx, cy, cz) in &comparators {
            let st = world.get_block_in(dim, cx, cy, cz);
            if let Some((_, _, powered)) = comparator_info_with(st, &regs) {
                let want = comparator_output_at(world, dim, cx, cy, cz, &regs) > 0;
                if want != powered {
                    let next = comparator_with_powered(st, &regs, want);
                    if next != st && world.set_block_in(dim, cx, cy, cz, next) {
                        early_updates.push((cx, cy, cz, next));
                    }
                }
            }
        }
        for &(tx, ty, tz) in &torches {
            early_updates.extend(self.refresh_redstone_torch_in(
                world,
                dim,
                tx,
                ty,
                tz,
                self.last_tick,
                false,
            ));
        }

        // Multi-source BFS for signal power (0..=15)
        let mut power_map: HashMap<(i32, i32, i32), u8> = HashMap::with_capacity(wires.len());
        let mut pq = VecDeque::new();
        for &(wx, wy, wz) in &wires {
            let mut max_src = 0u8;
            for (dx, dy, dz) in [
                (1, 0, 0),
                (-1, 0, 0),
                (0, 0, 1),
                (0, 0, -1),
                (0, 1, 0),
                (0, -1, 0),
            ] {
                let nb = world.get_block_in(dim, wx + dx, wy + dy, wz + dz);
                // Comparators contribute their evaluated level (not a flat
                // 15); handled after this loop.
                if comparator_info_with(nb, &regs).is_some() {
                    continue;
                }
                // Exclude this wire itself: the block below a wire reads
                // "wire above with old power > 0" as strongly powered,
                // which would make a powered wire sustain itself forever.
                if powers_neighbor_with(nb, -dx, -dy, -dz, &regs)
                    || is_block_strongly_powered_excluding(
                        world,
                        dim,
                        wx + dx,
                        wy + dy,
                        wz + dz,
                        Some((wx, wy, wz)),
                        &regs,
                    )
                {
                    max_src = 15;
                    break;
                }
            }
            if max_src < 15 {
                for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    let (cx, cy, cz) = (wx + dx, wy, wz + dz);
                    let nb = world.get_block_in(dim, cx, cy, cz);
                    if let Some((facing, _, _)) = comparator_info_with(nb, &regs)
                        && repeater_front_dir(facing) == (-dx, -dz)
                    {
                        max_src = max_src.max(comparator_output_at(world, dim, cx, cy, cz, &regs));
                    }
                }
            }
            power_map.insert((wx, wy, wz), max_src);
            if max_src > 1 {
                pq.push_back((wx, wy, wz, max_src));
            }
        }

        while let Some((wx, wy, wz, p)) = pq.pop_front() {
            if p <= 1 {
                continue;
            }
            let next_p = p - 1;
            let above_solid =
                is_solid_for_wire_with(world.get_block_in(dim, wx, wy + 1, wz), &regs);
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let side_blk = world.get_block_in(dim, wx + dx, wy, wz + dz);
                let candidates = [
                    (wx + dx, wy, wz + dz, is_redstone_wire_with(side_blk, &regs)),
                    (
                        wx + dx,
                        wy + 1,
                        wz + dz,
                        !above_solid
                            && is_solid_for_wire_with(side_blk, &regs)
                            && is_redstone_wire_with(
                                world.get_block_in(dim, wx + dx, wy + 1, wz + dz),
                                &regs,
                            ),
                    ),
                    (
                        wx + dx,
                        wy - 1,
                        wz + dz,
                        !is_solid_for_wire_with(side_blk, &regs)
                            && is_redstone_wire_with(
                                world.get_block_in(dim, wx + dx, wy - 1, wz + dz),
                                &regs,
                            ),
                    ),
                ];
                for (nx, ny, nz, ok) in candidates {
                    if ok
                        && let Some(cur_p) = power_map.get_mut(&(nx, ny, nz))
                        && next_p > *cur_p
                    {
                        *cur_p = next_p;
                        pq.push_back((nx, ny, nz, next_p));
                    }
                }
            }
        }

        let mut updates = early_updates;
        for &(wx, wy, wz) in &wires {
            let cur = world.get_block_in(dim, wx, wy, wz);
            let (mut east, mut north, mut south, mut west) =
                compute_wire_connections(world, dim, wx, wy, wz);
            if (east, north, south, west)
                == (
                    WireConnection::None,
                    WireConnection::None,
                    WireConnection::None,
                    WireConnection::None,
                )
            {
                let cur_is_dot =
                    RedstoneWireState::from_state_id_with(cur, &regs).is_some_and(|w| {
                        w.east == WireConnection::None
                            && w.north == WireConnection::None
                            && w.south == WireConnection::None
                            && w.west == WireConnection::None
                    });
                if !cur_is_dot {
                    east = WireConnection::Side;
                    north = WireConnection::Side;
                    south = WireConnection::Side;
                    west = WireConnection::Side;
                }
            }
            let power = power_map.get(&(wx, wy, wz)).copied().unwrap_or(0);
            let target = RedstoneWireState {
                east,
                north,
                power,
                south,
                west,
            }
            .to_state_id_with(&regs);
            if cur != target && world.set_block_in(dim, wx, wy, wz, target) {
                updates.push((wx, wy, wz, target));
            }
        }

        for (lx, ly, lz) in lamps {
            let mut lit = false;
            for (dx, dy, dz) in [
                (1, 0, 0),
                (-1, 0, 0),
                (0, 0, 1),
                (0, 0, -1),
                (0, 1, 0),
                (0, -1, 0),
            ] {
                let nb = world.get_block_in(dim, lx + dx, ly + dy, lz + dz);
                if powers_neighbor_with(nb, -dx, -dy, -dz, &regs) {
                    lit = true;
                    break;
                }
                if let Some(ws) = RedstoneWireState::from_state_id_with(nb, &regs)
                    && ws.power > 0
                {
                    lit = true;
                    break;
                }
            }
            let target = if lit { lamp_on } else { lamp_off };
            let cur = world.get_block_in(dim, lx, ly, lz);
            if cur != target && world.set_block_in(dim, lx, ly, lz, target) {
                updates.push((lx, ly, lz, target));
            }
        }

        for dx in -2_i32..=2 {
            for dy in -2_i32..=2 {
                for dz in -2_i32..=2 {
                    if dx.abs() + dy.abs() + dz.abs() > 2 {
                        continue;
                    }
                    let py = y + dy;
                    if (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&py)
                        && piston_info_with(world.get_block_in(dim, x + dx, py, z + dz), &regs)
                            .is_some()
                    {
                        updates.extend(self.update_piston_at_in(world, dim, x + dx, py, z + dz));
                    }
                }
            }
        }

        for (rx, ry, rz) in repeaters {
            let blk = world.get_block_in(dim, rx, ry, rz);
            if let Some((delay, _, _, _)) = repeater_info_with(blk, &regs) {
                self.push(ScheduledEntry {
                    due_tick: self.last_tick.saturating_add(
                        u64::from(super::mechanics::repeater_delay_ticks(delay)) * 2,
                    ),
                    dim,
                    x: rx,
                    y: ry,
                    z: rz,
                    action: SimAction::RepeaterTick,
                });
            }
        }

        updates
    }

    /// Cycles a `minecraft:repeater` delay (1 -> 2 -> 3 -> 4 -> 1) and returns the new block state.
    pub fn repeater_cycle_delay_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<u16> {
        let regs = std::sync::Arc::clone(world.registries());
        let repeater = regs.block_by_name("minecraft:repeater")?;
        let state = world.get_block_in(dim, x, y, z);
        let (delay, _, _, _) = repeater_info_with(state, &regs)?;
        let rel = state - repeater.min_state;
        let next_delay_idx = u16::from(delay % 4);
        let next = repeater.min_state + next_delay_idx * 16 + (rel % 16);
        if world.set_block_in(dim, x, y, z, next) {
            self.push(ScheduledEntry {
                due_tick: self.last_tick.saturating_add(
                    u64::from(super::mechanics::repeater_delay_ticks(delay % 4 + 1)) * 2,
                ),
                dim,
                x,
                y,
                z,
                action: SimAction::RepeaterTick,
            });
            Some(next)
        } else {
            None
        }
    }

    /// Toggles a `minecraft:comparator` mode (`compare` <-> `subtract`) and returns the new block state.
    pub fn comparator_toggle_mode_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<u16> {
        let regs = std::sync::Arc::clone(world.registries());
        let comp = regs.block_by_name("minecraft:comparator")?;
        let state = world.get_block_in(dim, x, y, z);
        if !(comp.min_state..=comp.max_state).contains(&state) {
            return None;
        }
        let next = comp.min_state + ((state - comp.min_state) ^ 2);
        if world.set_block_in(dim, x, y, z, next) {
            Some(next)
        } else {
            None
        }
    }

    /// Overworld wrapper for [`Self::toggle_lever_in`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn toggle_lever(
        &mut self,
        world: &mut WorldState,
        x: i32,
        y: i32,
        z: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        self.toggle_lever_in(world, DimensionId::Overworld, x, y, z)
    }

    /// Detonates TNT at `(x, y, z)` in `dim`, carving blocks within `radius` (preserving bedrock `85`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn detonate_tnt_in(
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        radius: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        let mut updates = Vec::new();
        let r = radius.clamp(1, 6);
        let r2 = r * r;
        for dx in -r..=r {
            for dy in -r..=r {
                for dz in -r..=r {
                    if dx * dx + dy * dy + dz * dz > r2 {
                        continue;
                    }
                    let bx = x + dx;
                    let by = y + dy;
                    let bz = z + dz;
                    if by <= MIN_WORLD_Y {
                        continue;
                    }
                    let bedrock = world.registries().blocks.bedrock.default_state;
                    let blk = world.get_block_in(dim, bx, by, bz);
                    if blk != 0 && blk != bedrock && world.set_block_in(dim, bx, by, bz, 0) {
                        updates.push((bx, by, bz, 0));
                    }
                }
            }
        }
        updates
    }

    /// Overworld wrapper for [`Self::detonate_tnt_in`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn detonate_tnt(
        world: &mut WorldState,
        x: i32,
        y: i32,
        z: i32,
        radius: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        Self::detonate_tnt_in(world, DimensionId::Overworld, x, y, z, radius)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registries::{Version26_3Registries, synthetic_26_3_test_provider};
    use crate::world::WorldState;
    use rad_core::registry_provider::{
        BlockRegistryEntry, RegistryProvider, RegistryProviderError, RegistryTagSet, TagDefinition,
        VersionMetadata,
    };
    use rad_core::version_package::BlockPropertyDef;
    use std::sync::Arc;

    #[derive(Debug)]
    struct TestBlockProperties {
        name: String,
        min_state: u16,
        properties: Vec<BlockPropertyDef>,
    }

    #[derive(Debug)]
    struct RedstoneTestProvider {
        blocks: Vec<BlockRegistryEntry>,
        properties: Vec<TestBlockProperties>,
        with_properties: bool,
    }

    fn test_property(name: &str, values: &[&str]) -> BlockPropertyDef {
        BlockPropertyDef {
            name: name.to_owned(),
            values: values.iter().map(|value| (*value).to_owned()).collect(),
        }
    }

    impl RedstoneTestProvider {
        fn new() -> Self {
            Self::build(true)
        }

        /// Same blocks, but without any property table (legacy version package).
        fn legacy() -> Self {
            Self::build(false)
        }

        fn build(with_properties: bool) -> Self {
            let base = synthetic_26_3_test_provider();
            let mut blocks = Vec::new();
            let mut next_state = 0u16;
            let extra = [
                ("minecraft:stone", 1u16),
                ("minecraft:redstone_block", 1),
                ("minecraft:repeater", 64),
                ("minecraft:piston", 12),
                ("minecraft:piston_head", 24),
                ("minecraft:sticky_piston", 12),
                ("minecraft:cobblestone_wall", 324),
                ("minecraft:comparator", 16),
                ("minecraft:observer", 12),
                ("minecraft:redstone_wall_torch", 8),
                ("minecraft:hopper", 6),
            ];
            let mut idx = 0u16;
            while let Some(entry) = base.block_by_state(idx) {
                let count = if entry.name == "minecraft:redstone_wire" {
                    1296
                } else {
                    entry.max_state - entry.min_state + 1
                };
                let min_state = next_state;
                let max_state = min_state + count - 1;
                blocks.push(BlockRegistryEntry {
                    block_id: blocks.len() as u16,
                    name: entry.name.clone(),
                    default_state: min_state,
                    min_state,
                    max_state,
                });
                next_state = max_state + 1;
                idx = entry.max_state + 1;
            }
            for (name, count) in extra {
                let min_state = next_state;
                let max_state = min_state + count - 1;
                blocks.push(BlockRegistryEntry {
                    block_id: blocks.len() as u16,
                    name: name.to_string(),
                    default_state: min_state,
                    min_state,
                    max_state,
                });
                next_state = max_state + 1;
            }
            let properties = [
                (
                    "minecraft:cobblestone_wall",
                    vec![
                        test_property("north", &["none", "low", "tall"]),
                        test_property("east", &["none", "low", "tall"]),
                        test_property("south", &["none", "low", "tall"]),
                        test_property("west", &["none", "low", "tall"]),
                        test_property("up", &["true", "false"]),
                        test_property("waterlogged", &["false", "true"]),
                    ],
                ),
                (
                    "minecraft:redstone_wire",
                    vec![
                        test_property("north", &["none", "side", "up"]),
                        test_property("east", &["none", "side", "up"]),
                        test_property("south", &["none", "side", "up"]),
                        test_property("west", &["none", "side", "up"]),
                        test_property(
                            "power",
                            &[
                                "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12",
                                "13", "14", "15",
                            ],
                        ),
                    ],
                ),
                (
                    "minecraft:piston",
                    vec![
                        test_property("facing", &["north", "east", "south", "west", "up", "down"]),
                        test_property("extended", &["false", "true"]),
                    ],
                ),
            ]
            .into_iter()
            .filter_map(|(name, properties)| {
                blocks
                    .iter()
                    .find(|block| block.name == name)
                    .map(|block| TestBlockProperties {
                        name: name.to_owned(),
                        min_state: block.min_state,
                        properties,
                    })
            })
            .collect();
            Self {
                blocks,
                properties,
                with_properties,
            }
        }
    }

    impl RegistryProvider for RedstoneTestProvider {
        fn metadata(&self) -> VersionMetadata {
            synthetic_26_3_test_provider().metadata()
        }

        fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
            self.blocks.iter().find(|b| b.name == name).cloned()
        }

        fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
            self.blocks
                .iter()
                .find(|b| state >= b.min_state && state <= b.max_state)
                .cloned()
        }

        fn block_properties(&self, block_name: &str) -> Option<&[BlockPropertyDef]> {
            if !self.with_properties {
                return None;
            }
            self.properties
                .iter()
                .find(|entry| entry.name == block_name)
                .map(|entry| entry.properties.as_slice())
        }

        fn state_property(&self, state: u16, property: &str) -> Option<&str> {
            if !self.with_properties {
                return None;
            }
            let block = self.block_by_state(state)?;
            let entry = self
                .properties
                .iter()
                .find(|entry| entry.name == block.name)?;
            state_property_in(&entry.properties, entry.min_state, state, property)
        }

        fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
            if !self.with_properties {
                return None;
            }
            let block = self.block_by_state(state)?;
            let entry = self
                .properties
                .iter()
                .find(|entry| entry.name == block.name)?;
            state_with_properties_in(&entry.properties, entry.min_state, state, properties)
        }

        fn item_by_name(&self, name: &str) -> Option<i32> {
            synthetic_26_3_test_provider().item_by_name(name)
        }

        fn item_name_by_id(&self, _id: i32) -> Option<&str> {
            None
        }

        fn entity_by_name(&self, name: &str) -> Option<i32> {
            synthetic_26_3_test_provider().entity_by_name(name)
        }

        fn menu_by_name(&self, name: &str) -> Option<i32> {
            synthetic_26_3_test_provider().menu_by_name(name)
        }

        fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            Ok(Vec::new())
        }

        fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            Ok(Vec::new())
        }

        fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
            Ok(Vec::new())
        }
    }

    fn property_stride(schema: &[BlockPropertyDef], index: usize) -> u32 {
        schema[index + 1..].iter().fold(1u32, |acc, property| {
            acc.saturating_mul(u32::try_from(property.values.len()).unwrap_or(u32::MAX))
        })
    }

    fn state_property_in<'a>(
        schema: &'a [BlockPropertyDef],
        min_state: u16,
        state: u16,
        property: &str,
    ) -> Option<&'a str> {
        let offset = u32::from(state.checked_sub(min_state)?);
        for (index, candidate) in schema.iter().enumerate() {
            if candidate.name != property {
                continue;
            }
            let stride = property_stride(schema, index);
            let digit = usize::try_from(offset / stride).ok()? % candidate.values.len();
            return candidate.values.get(digit).map(String::as_str);
        }
        None
    }

    fn state_with_properties_in(
        schema: &[BlockPropertyDef],
        min_state: u16,
        state: u16,
        properties: &[(&str, &str)],
    ) -> Option<u16> {
        if schema.is_empty() {
            return None;
        }
        let mut offset = u32::from(state.checked_sub(min_state)?);
        for (name, value) in properties {
            let Some(index) = schema.iter().position(|property| property.name == *name) else {
                continue;
            };
            let property = &schema[index];
            let Some(new_digit) = property
                .values
                .iter()
                .position(|candidate| candidate == value)
            else {
                continue;
            };
            let stride = property_stride(schema, index);
            let old_digit = usize::try_from(offset / stride).ok()? % property.values.len();
            offset = offset - u32::try_from(old_digit).ok()? * stride
                + u32::try_from(new_digit).ok()? * stride;
        }
        min_state.checked_add(u16::try_from(offset).ok()?)
    }

    #[test]
    fn wall_shape_uses_wall_side_values_and_straight_line_post_rule() {
        let regs = Arc::new(
            Version26_3Registries::from_provider(Arc::new(RedstoneTestProvider::new()), true)
                .expect("redstone test registries"),
        );
        let mut world = WorldState::new_with_registries(None, Arc::clone(&regs));
        let wall = regs
            .block_by_name("minecraft:cobblestone_wall")
            .unwrap()
            .default_state;

        // Corner: an adjacent wall to the east connects as `tall` and keeps the post.
        assert!(world.set_block(1, 64, 0, wall));
        assert!(world.set_block(2, 64, 0, wall));
        let corner = crate::world::sim::block_shapes::updated_shape_state(
            &mut world,
            DimensionId::Overworld,
            1,
            64,
            0,
            wall,
            &regs,
        )
        .expect("corner wall shape should change");
        assert_eq!(regs.state_property(corner, "east"), Some("low"));
        assert_eq!(regs.state_property(corner, "north"), Some("none"));
        assert_eq!(regs.state_property(corner, "up"), Some("true"));

        // A connected wall above raises the side to `tall`.
        let above = regs
            .state_with_properties(wall, &[("east", "low")])
            .expect("wall above state");
        assert!(world.set_block(1, 65, 0, above));
        let supported = crate::world::sim::block_shapes::updated_shape_state(
            &mut world,
            DimensionId::Overworld,
            1,
            64,
            0,
            corner,
            &regs,
        )
        .expect("supported wall shape should change");
        assert_eq!(regs.state_property(supported, "east"), Some("tall"));

        // Straight N-S run: no centre post.
        assert!(world.set_block(5, 64, 5, wall));
        assert!(world.set_block(5, 64, 4, wall));
        assert!(world.set_block(5, 64, 6, wall));
        let straight = crate::world::sim::block_shapes::updated_shape_state(
            &mut world,
            DimensionId::Overworld,
            5,
            64,
            5,
            wall,
            &regs,
        )
        .expect("straight wall shape should change");
        assert_eq!(regs.state_property(straight, "north"), Some("low"));
        assert_eq!(regs.state_property(straight, "south"), Some("low"));
        assert_eq!(regs.state_property(straight, "up"), Some("false"));
    }

    #[test]
    fn redstone_wire_roundtrips_through_named_properties() {
        let regs = Arc::new(
            Version26_3Registries::from_provider(Arc::new(RedstoneTestProvider::new()), true)
                .expect("redstone test registries"),
        );
        let wire = RedstoneWireState {
            east: WireConnection::Up,
            north: WireConnection::Side,
            power: 7,
            south: WireConnection::None,
            west: WireConnection::Side,
        };
        let state = wire.to_state_id_with(&regs);
        assert_eq!(regs.state_property(state, "east"), Some("up"));
        assert_eq!(regs.state_property(state, "north"), Some("side"));
        assert_eq!(regs.state_property(state, "south"), Some("none"));
        assert_eq!(regs.state_property(state, "west"), Some("side"));
        assert_eq!(regs.state_property(state, "power"), Some("7"));
        assert_eq!(
            RedstoneWireState::from_state_id_with(state, &regs),
            Some(wire)
        );
    }

    #[test]
    fn orient_piston_uses_named_facing() {
        let regs = Arc::new(
            Version26_3Registries::from_provider(Arc::new(RedstoneTestProvider::new()), true)
                .expect("redstone test registries"),
        );
        let piston = regs
            .block_by_name("minecraft:piston")
            .unwrap()
            .default_state;
        // Looking north (yaw 180) makes the piston face south.
        let oriented = orient_block_on_place_with(piston, 180.0, 0.0, 1, 0.5, &regs);
        assert_eq!(regs.state_property(oriented, "facing"), Some("south"));
        assert_eq!(regs.state_property(oriented, "extended"), Some("false"));
    }

    #[test]
    fn legacy_provider_falls_back_to_offset_arithmetic() {
        let regs = Arc::new(
            Version26_3Registries::from_provider(Arc::new(RedstoneTestProvider::legacy()), true)
                .expect("legacy redstone test registries"),
        );
        // Piston orientation without a property table uses the historical offsets:
        // min + 6 (extended=false) + opposite six-way direction.
        let piston = regs.block_by_name("minecraft:piston").unwrap();
        let oriented = orient_block_on_place_with(piston.default_state, 180.0, 0.0, 1, 0.5, &regs);
        assert_eq!(oriented, piston.min_state + 8);

        // Redstone wire round-trips through the legacy index layout.
        let wire = RedstoneWireState {
            east: WireConnection::None,
            north: WireConnection::Side,
            power: 9,
            south: WireConnection::Up,
            west: WireConnection::None,
        };
        let state = wire.to_state_id_with(&regs);
        assert_eq!(
            RedstoneWireState::from_state_id_with(state, &regs),
            Some(wire)
        );
    }

    #[test]
    fn repeater_directions_match_vanilla_facing() {
        // facing=north (0): input at north (0, -1), output to south (0, 1)
        assert_eq!(repeater_back_dir(0), (0, -1));
        assert_eq!(repeater_front_dir(0), (0, 1));
        // facing=south (1): input at south (0, 1), output to north (0, -1)
        assert_eq!(repeater_back_dir(1), (0, 1));
        assert_eq!(repeater_front_dir(1), (0, -1));
        // facing=west (2): input at west (-1, 0), output to east (1, 0)
        assert_eq!(repeater_back_dir(2), (-1, 0));
        assert_eq!(repeater_front_dir(2), (1, 0));
        // facing=east (3): input at east (1, 0), output to west (-1, 0)
        assert_eq!(repeater_back_dir(3), (1, 0));
        assert_eq!(repeater_front_dir(3), (-1, 0));
    }

    #[test]
    fn repeater_powers_forward_wire_and_extends_piston() {
        let regs = Arc::new(
            Version26_3Registries::from_provider(Arc::new(RedstoneTestProvider::new()), true)
                .expect("redstone test registries"),
        );
        let mut world = WorldState::new_with_registries(None, Arc::clone(&regs));
        let mut sim = WorldSim::default();

        let stone = regs.block_by_name("minecraft:stone").unwrap().default_state;
        let redstone_block = regs
            .block_by_name("minecraft:redstone_block")
            .unwrap()
            .default_state;
        let wire_unpowered = RedstoneWireState {
            east: WireConnection::None,
            north: WireConnection::None,
            power: 0,
            south: WireConnection::None,
            west: WireConnection::None,
        }
        .to_state_id_with(&regs);
        let rep_min = regs.block_by_name("minecraft:repeater").unwrap().min_state;
        // facing=west (2) -> input from west (-1, 0), outputs east (+1, 0).
        // delay=1 (0), facing=west (2*4=8), locked=false (2), powered=false (1) => offset 11.
        let repeater_west_unpowered = rep_min + 11;
        let piston_min = regs.block_by_name("minecraft:piston").unwrap().min_state;
        // piston: facing=east, extended=false
        let piston_east = regs
            .state_with_properties(piston_min, &[("facing", "east"), ("extended", "false")])
            .unwrap_or(piston_min + 7);

        for x in 0..=8 {
            assert!(world.set_block(x, 63, 0, stone));
        }
        assert!(world.set_block(1, 64, 0, redstone_block));
        assert!(world.set_block(2, 64, 0, wire_unpowered));
        assert!(world.set_block(3, 64, 0, repeater_west_unpowered));
        assert!(world.set_block(4, 64, 0, wire_unpowered));
        assert!(world.set_block(5, 64, 0, piston_east));

        sim.update_redstone_around_in(&mut world, DimensionId::Overworld, 1, 64, 0);
        sim.on_block_changed(&mut world, 3, 64, 0, 0);
        for tick in 1..=6 {
            sim.step(&mut world, tick);
        }

        // Repeater should now be powered (even offset, powered=true=0)
        let rep_state = world.get_block(3, 64, 0);
        assert_eq!((rep_state - rep_min) % 2, 0, "repeater should be powered");

        // Wire in front of repeater (at x=4) should be powered at 15
        let front_wire = RedstoneWireState::from_state_id_with(world.get_block(4, 64, 0), &regs)
            .expect("front block should be redstone wire");
        assert_eq!(front_wire.power, 15);

        // Piston at x=5 should be extended and head at x=6
        let piston_state = world.get_block(5, 64, 0);
        let piston_extended = match regs.state_property(piston_state, "extended") {
            Some(extended) => extended == "true",
            None => piston_state - piston_min < 6,
        };
        assert!(
            piston_extended,
            "piston should be extended, got state {piston_state}"
        );
        let head_min = regs
            .block_by_name("minecraft:piston_head")
            .unwrap()
            .min_state;
        let head_max = regs
            .block_by_name("minecraft:piston_head")
            .unwrap()
            .max_state;
        let head_state = world.get_block(6, 64, 0);
        assert!(
            head_state >= head_min && head_state <= head_max,
            "piston head should be placed at x=6"
        );
    }

    fn legacy_test_world() -> (WorldState, std::sync::Arc<Version26_3Registries>) {
        let regs = std::sync::Arc::new(
            Version26_3Registries::from_provider(Arc::new(RedstoneTestProvider::legacy()), true)
                .expect("legacy redstone test registries"),
        );
        (
            WorldState::new_with_registries(None, Arc::clone(&regs)),
            regs,
        )
    }

    fn block(regs: &Version26_3Registries, name: &str) -> u16 {
        regs.block_by_name(name)
            .unwrap_or_else(|| panic!("missing test block {name}"))
            .default_state
    }

    #[test]
    fn comparator_compare_and_subtract_drive_front_wire() {
        let (mut world, regs) = legacy_test_world();
        let mut sim = WorldSim::default();
        let stone = block(&regs, "minecraft:stone");
        // Support only under the comparator: a solid under a wire would
        // feedback through is_block_strongly_powered_at (pre-existing).
        assert!(world.set_block(5, 63, 0, stone));
        let wire = |power: u8| {
            RedstoneWireState {
                east: WireConnection::None,
                north: WireConnection::None,
                power,
                south: WireConnection::None,
                west: WireConnection::None,
            }
            .to_state_id_with(&regs)
        };
        // Comparator at x=5 facing west (input from x=4, output to x=6):
        // legacy rel = facing(2)*4 + mode*2 + powered_digit(false=1) = 9.
        let comp_min = regs
            .block_by_name("minecraft:comparator")
            .unwrap()
            .min_state;
        assert!(world.set_block(5, 64, 0, comp_min + 9));
        assert!(world.set_block(4, 64, 0, wire(10))); // back signal 10
        assert!(world.set_block(5, 64, -1, wire(4))); // side signal 4
        assert!(world.set_block(6, 64, 0, wire(0))); // front wire

        sim.refresh_comparator_in(&mut world, DimensionId::Overworld, 5, 64, 0);
        let front = RedstoneWireState::from_state_id_with(world.get_block(6, 64, 0), &regs)
            .expect("front wire");
        assert_eq!(front.power, 10, "compare mode passes back >= side");

        // Raise side above back: compare output drops to 0.
        assert!(world.set_block(5, 64, -1, wire(12)));
        sim.refresh_comparator_in(&mut world, DimensionId::Overworld, 5, 64, 0);
        let front = RedstoneWireState::from_state_id_with(world.get_block(6, 64, 0), &regs)
            .expect("front wire");
        assert_eq!(front.power, 0, "compare mode zeroes when side > back");

        // Subtract mode: back(10) - side(4) = 6.
        assert!(world.set_block(5, 64, -1, wire(4)));
        let toggled = sim
            .comparator_toggle_mode_in(&mut world, DimensionId::Overworld, 5, 64, 0)
            .expect("toggle comparator mode");
        assert_eq!(comparator_info_with(toggled, &regs), Some((2, true, false)));
        sim.refresh_comparator_in(&mut world, DimensionId::Overworld, 5, 64, 0);
        let front = RedstoneWireState::from_state_id_with(world.get_block(6, 64, 0), &regs)
            .expect("front wire");
        assert_eq!(front.power, 6, "subtract mode outputs back - side");
    }

    #[test]
    fn observer_pulses_for_two_ticks_on_front_block_change() {
        let (mut world, regs) = legacy_test_world();
        let mut sim = WorldSim::default();
        let stone = block(&regs, "minecraft:stone");
        // Support under observer + watched cell only (see comparator test).
        assert!(world.set_block(5, 63, 0, stone));
        assert!(world.set_block(6, 63, 0, stone));
        let wire0 = RedstoneWireState {
            east: WireConnection::None,
            north: WireConnection::None,
            power: 0,
            south: WireConnection::None,
            west: WireConnection::None,
        }
        .to_state_id_with(&regs);
        // Observer at x=5 facing east (sixway 1): legacy rel = 1*2 + 1 = 3.
        let obs_min = regs.block_by_name("minecraft:observer").unwrap().min_state;
        assert!(world.set_block(5, 64, 0, obs_min + 3));
        assert!(world.set_block(6, 64, 0, stone)); // watched cell
        assert!(world.set_block(4, 64, 0, wire0)); // output wire behind

        // Break the watched block and notify like the net play path does.
        assert!(world.set_block(6, 64, 0, 0));
        sim.on_block_changed_in(&mut world, DimensionId::Overworld, 6, 64, 0, 0);
        sim.step(&mut world, 1);
        let state = world.get_block(5, 64, 0);
        assert_eq!(observer_info_with(state, &regs), Some((1, true)));
        let wire = RedstoneWireState::from_state_id_with(world.get_block(4, 64, 0), &regs)
            .expect("output wire");
        assert_eq!(wire.power, 15, "observer pulse powers the wire behind it");

        sim.step(&mut world, 3);
        let state = world.get_block(5, 64, 0);
        assert_eq!(observer_info_with(state, &regs), Some((1, false)));
        let wire = RedstoneWireState::from_state_id_with(world.get_block(4, 64, 0), &regs)
            .expect("output wire");
        assert_eq!(wire.power, 0, "pulse ends after two ticks");
    }

    #[test]
    fn redstone_torch_inverts_on_support_power_and_burns_out() {
        let (mut world, regs) = legacy_test_world();
        let mut sim = WorldSim::default();
        let stone = block(&regs, "minecraft:stone");
        let torch_min = regs
            .block_by_name("minecraft:redstone_torch")
            .unwrap()
            .min_state;
        let lever_min = regs.block_by_name("minecraft:lever").unwrap().min_state;
        // Stone support at (1,64,0), torch on top; lever (legacy rel 0 =
        // powered) beside the stone strongly powers it.
        assert!(world.set_block(1, 64, 0, stone));
        assert!(world.set_block(1, 65, 0, torch_min));
        assert!(world.set_block(0, 64, 0, lever_min));
        let updates =
            sim.refresh_redstone_torch_in(&mut world, DimensionId::Overworld, 1, 65, 0, 0, true);
        assert!(!updates.is_empty());
        assert_eq!(
            redstone_torch_lit_with(world.get_block(1, 65, 0), &regs),
            Some(false),
            "torch inverts off when its support is strongly powered"
        );
        // Lever off -> torch relights.
        assert!(world.set_block(0, 64, 0, lever_min + 1));
        sim.refresh_redstone_torch_in(&mut world, DimensionId::Overworld, 1, 65, 0, 0, true);
        assert_eq!(
            redstone_torch_lit_with(world.get_block(1, 65, 0), &regs),
            Some(true)
        );

        // Burnout: flip the lever every tick; after 60 toggles inside the
        // window the torch stays unlit even with the support unpowered.
        // (Lever is currently off / torch lit; 62 flips leave it off again.)
        for tick in 1..=62u64 {
            sim.on_block_changed_in(&mut world, DimensionId::Overworld, 0, 64, 0, tick);
            sim.toggle_lever_in(&mut world, DimensionId::Overworld, 0, 64, 0);
        }
        assert_eq!(
            lever_is_powered_with(world.get_block(0, 64, 0), &regs),
            Some(false),
            "62 flips from off must end off"
        );
        assert_eq!(
            redstone_torch_lit_with(world.get_block(1, 65, 0), &regs),
            Some(false),
            "burned-out torch stays unlit despite unpowered support"
        );
    }

    #[test]
    fn repeater_side_lock_holds_output_until_unlock() {
        let (mut world, regs) = legacy_test_world();
        let mut sim = WorldSim::default();
        let stone = block(&regs, "minecraft:stone");
        let redstone_block = block(&regs, "minecraft:redstone_block");
        let wire0 = RedstoneWireState {
            east: WireConnection::None,
            north: WireConnection::None,
            power: 0,
            south: WireConnection::None,
            west: WireConnection::None,
        }
        .to_state_id_with(&regs);
        for x in 0..=4 {
            assert!(world.set_block(x, 63, 0, stone));
        }
        assert!(world.set_block(2, 63, 1, stone));
        assert!(world.set_block(2, 63, 2, stone));
        // Repeater facing west: input from x=1 (west), output to x=3.
        let rep_min = regs.block_by_name("minecraft:repeater").unwrap().min_state;
        let repeater = rep_min + 11; // delay1, facing west(2), unlocked, unpowered
        assert!(world.set_block(2, 64, 0, repeater));
        assert!(world.set_block(1, 64, 0, redstone_block));
        assert!(world.set_block(3, 64, 0, wire0));

        sim.on_block_changed(&mut world, 2, 64, 0, 0);
        sim.step(&mut world, 2);
        assert_eq!(
            repeater_info_with(world.get_block(2, 64, 0), &regs),
            Some((1, 2, false, true)),
            "repeater powers after its delay"
        );

        // Remove the back source but side-lock with a strongly powered
        // stone at (2,64,1) (redstone block at (2,64,2) powers it).
        assert!(world.set_block(1, 64, 0, 0));
        assert!(world.set_block(2, 64, 1, stone));
        assert!(world.set_block(2, 64, 2, redstone_block));
        sim.on_block_changed(&mut world, 2, 64, 0, 10);
        sim.step(&mut world, 12);
        assert_eq!(
            repeater_info_with(world.get_block(2, 64, 0), &regs),
            Some((1, 2, true, true)),
            "side-locked repeater holds its output"
        );

        // Unlock: output follows the (absent) back input again.
        assert!(world.set_block(2, 64, 2, 0));
        sim.on_block_changed(&mut world, 2, 64, 0, 20);
        sim.step(&mut world, 22);
        assert_eq!(
            repeater_info_with(world.get_block(2, 64, 0), &regs),
            Some((1, 2, false, false)),
            "unlocked repeater follows its back input"
        );
    }

    #[test]
    fn piston_push_limit_and_headless_rule_by_profile() {
        use crate::config::{SimulationProfile, SimulationRules};
        // 12-block chain extends; 13-block chain does not move.
        for (chain_len, should_extend) in [(12usize, true), (13usize, false)] {
            let (mut world, regs) = legacy_test_world();
            let mut sim = WorldSim::default();
            let stone = block(&regs, "minecraft:stone");
            let piston_min = regs.block_by_name("minecraft:piston").unwrap().min_state;
            let lever_min = regs.block_by_name("minecraft:lever").unwrap().min_state;
            assert!(world.set_block(0, 64, 0, piston_min + 7)); // east, retracted
            assert!(world.set_block(-1, 64, 0, lever_min)); // legacy rel0 = powered
            for i in 1..=chain_len {
                assert!(world.set_block(i as i32, 64, 0, stone));
            }
            sim.update_piston_at_in(&mut world, DimensionId::Overworld, 0, 64, 0);
            let extended = piston_info_with(world.get_block(0, 64, 0), &regs)
                .map(|(_, ext, _)| ext)
                .unwrap_or(false);
            assert_eq!(extended, should_extend, "chain of {chain_len}");
            if should_extend {
                assert_eq!(world.get_block(chain_len as i32 + 1, 64, 0), stone);
            }
        }

        // Headless sticky retract: balanced refuses the pull, vanilla pulls.
        for (profile, should_pull) in [
            (SimulationProfile::Balanced, false),
            (SimulationProfile::Vanilla, true),
        ] {
            let (mut world, regs) = legacy_test_world();
            let mut sim = WorldSim::default();
            sim.set_rules(SimulationRules::for_profile(profile));
            let stone = block(&regs, "minecraft:stone");
            let sticky_min = regs
                .block_by_name("minecraft:sticky_piston")
                .unwrap()
                .min_state;
            let lever_min = regs.block_by_name("minecraft:lever").unwrap().min_state;
            // Extended sticky piston facing east (legacy rel 1), head cell
            // (1,64,0) empty (headless), stone pull target at x=2, lever
            // OFF at x=-1 (legacy rel 1).
            assert!(world.set_block(0, 64, 0, sticky_min + 1));
            assert!(world.set_block(2, 64, 0, stone));
            assert!(world.set_block(-1, 64, 0, lever_min + 1));
            sim.update_piston_at_in(&mut world, DimensionId::Overworld, 0, 64, 0);
            assert_eq!(
                world.get_block(2, 64, 0),
                if should_pull { 0 } else { stone },
                "{profile} headless pull"
            );
            if should_pull {
                assert_eq!(world.get_block(1, 64, 0), stone);
            }
        }
    }

    #[test]
    fn hopper_transfers_one_item_per_cooldown_cycle() {
        let (mut world, regs) = legacy_test_world();
        let mut sim = WorldSim::default();
        let mut containers = crate::world::containers::ContainerStore::default();
        let hopper = block(&regs, "minecraft:hopper");
        let dim = DimensionId::Overworld;
        assert!(world.set_block(0, 64, 0, hopper));
        sim.on_block_changed_in(&mut world, dim, 0, 64, 0, 0);
        containers.ensure_chest_in(dim, 0, 65, 0);
        containers.ensure_chest_in(dim, 0, 63, 0);
        let mut src = vec![
            rad_core::packet::play::SimpleSlot::default();
            crate::world::containers::CHEST_SLOTS
        ];
        src[0] = rad_core::packet::play::SimpleSlot {
            count: 3,
            item_id: 1,
        };
        containers.set_chest_slots_in(dim, 0, 65, 0, src, Vec::new());

        assert_eq!(sim.tick_hoppers(&mut world, &mut containers), 1);
        let dst = containers.get_chest_mut_in(dim, 0, 63, 0).unwrap();
        assert_eq!(dst[0].count, 1, "one item transferred");
        // Cooldown: immediate retries transfer nothing.
        assert_eq!(sim.tick_hoppers(&mut world, &mut containers), 0);
        // 8 more ticks drain the cooldown; the next attempt transfers again.
        let mut extra = 0;
        for _ in 0..9 {
            extra += sim.tick_hoppers(&mut world, &mut containers);
        }
        assert_eq!(extra, 1);
        let dst = containers.get_chest_mut_in(dim, 0, 63, 0).unwrap();
        assert_eq!(dst[0].count, 2);
    }
}
