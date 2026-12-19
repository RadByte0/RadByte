//! World simulation: scheduled block ticks, gravity blocks, fluid spread, crops, redstone, and furnaces.

mod block_shapes;
#[allow(missing_docs)]
pub mod fluids_fire_gravity;
mod furnace;
/// Stored-light relight engine and growth helpers (moved to
/// `crate::world_core::light`; re-exported here so `sim::lighting_and_growth::*`
/// paths keep working).
pub use crate::world_core::light as lighting_and_growth;
#[allow(missing_docs)]
pub mod mechanics;
mod redstone;
#[cfg(test)]
mod state_oracle;

pub(crate) use block_shapes::{chest_type_for_placement, door_hinge_at};
pub use furnace::{FurnaceEntity, FurnaceKind, FurnaceStore};
pub use redstone::{RedstoneWireState, WireConnection};
use redstone::{
    button_is_powered_with, button_toggle_state_with, comparator_info_with,
    is_block_strongly_powered_at, is_redstone_torch_with, observer_front_offset,
    observer_info_with, powers_neighbor_with, repeater_back_dir, repeater_front_dir,
    repeater_info_with, wall_torch_support_offset_and_item_with,
};
pub(crate) use redstone::{
    floor_dependent_item_with, is_redstone_wire_with, orient_block_on_place_with,
    piston_partner_pos, supports_redstone_with,
};

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;

use rad_core::packet::play::SimpleSlot;
use rad_core::registry_provider::TagDefinition;
use serde::{Deserialize, Serialize};

use crate::config::SimulationRules;
use crate::registries::Version26_3Registries;
use crate::world::WorldState;
use crate::world::anvil::{MAX_WORLD_Y_MINUS_1, MIN_WORLD_Y};
use crate::world::worldgen::DimensionId;

/// Vanilla comparator container signal (`0..=15`) for a slot list:
/// `floor(filled_fraction * 14) + 1` (capped at 15), `0` when empty,
/// where `filled_fraction` is the mean per-slot fill ratio. Per-slot
/// maxima are approximated as `64` (the `SimpleSlot` form carries no
/// item max-stack data); unstackable-heavy containers therefore under-
/// read slightly versus vanilla, documented approximation.
#[must_use]
pub fn container_comparator_signal_from_slots(slots: &[SimpleSlot]) -> u8 {
    if slots.is_empty() {
        return 0;
    }
    let mut fill_sum = 0.0f32;
    let mut has_any = false;
    for slot in slots {
        if slot.count > 0 {
            has_any = true;
            fill_sum += (slot.count.min(64) as f32) / 64.0;
        }
    }
    mechanics::container_comparator_signal(fill_sum / slots.len() as f32, has_any)
}

fn is_gravity_block(state: u16, regs: &Version26_3Registries) -> bool {
    // Single live implementation (incl. pointed dripstone) via the shared
    // name rule; the duplicate list that omitted dripstone is gone.
    regs.block_by_state(state)
        .is_some_and(|block| fluids_fire_gravity::is_gravity_block_name(&block.name))
}

fn is_fall_through(state: u16, regs: &Version26_3Registries) -> bool {
    regs.is_air_state(state) || regs.is_fluid_state(state)
}

/// Face-adjacent neighbour offsets used by leaf and two-block propagation.
const NEIGHBOR_OFFSETS: [(i32, i32, i32); 6] = [
    (0, 1, 0),
    (0, -1, 0),
    (1, 0, 0),
    (-1, 0, 0),
    (0, 0, 1),
    (0, 0, -1),
];

/// Upper bound on the leaves visited while recomputing one leaf component.
const MAX_LEAF_COMPONENT: usize = 4096;

/// Returns `true` when `state` belongs to a block whose name satisfies `predicate`.
fn block_name_matches(
    state: u16,
    regs: &Version26_3Registries,
    predicate: impl FnOnce(&str) -> bool,
) -> bool {
    regs.block_by_state(state)
        .is_some_and(|block| predicate(&block.name))
}

/// Returns `true` for `minecraft:*_leaves`.
fn is_leaves_state(state: u16, regs: &Version26_3Registries) -> bool {
    block_name_matches(state, regs, |name| name.ends_with("_leaves"))
}

/// Returns `true` for `minecraft:*_log` / `minecraft:*_wood` blocks.
fn is_log_or_wood_state(state: u16, regs: &Version26_3Registries) -> bool {
    block_name_matches(state, regs, |name| {
        name.ends_with("_log") || name.ends_with("_wood")
    })
}

/// Returns `true` for bed blocks (`minecraft:*_bed`).
fn is_bed_state(state: u16, regs: &Version26_3Registries) -> bool {
    block_name_matches(state, regs, |name| name.ends_with("_bed"))
}

/// Returns `true` for vanilla double plants that share a two-block column.
fn is_tall_plant_state(state: u16, regs: &Version26_3Registries) -> bool {
    block_name_matches(state, regs, |name| {
        matches!(
            name,
            "minecraft:tall_grass"
                | "minecraft:large_fern"
                | "minecraft:sunflower"
                | "minecraft:lilac"
                | "minecraft:rose_bush"
                | "minecraft:peony"
        )
    })
}

/// Returns `true` for blocks that occupy two positions (beds and double plants).
fn is_two_block_state(state: u16, regs: &Version26_3Registries) -> bool {
    is_bed_state(state, regs) || is_tall_plant_state(state, regs)
}

/// Horizontal offset `(dx, dz)` for a horizontal facing property value.
fn facing_offset(facing: &str) -> (i32, i32) {
    match facing {
        "north" => (0, -1),
        "south" => (0, 1),
        "west" => (-1, 0),
        _ => (1, 0),
    }
}

/// Horizontal direction a player faces for `yaw`, matching placement orientation.
#[cfg_attr(not(test), allow(dead_code))]
fn horizontal_facing_from_yaw(yaw: f32) -> &'static str {
    let y = yaw.rem_euclid(360.0);
    if !(45.0..315.0).contains(&y) {
        "south"
    } else if y < 135.0 {
        "west"
    } else if y < 225.0 {
        "north"
    } else {
        "east"
    }
}

/// Position of the other half of a bed from `part` and `facing`.
fn bed_companion_pos(pos: (i32, i32, i32), part: &str, facing: &str) -> (i32, i32, i32) {
    let (dx, dz) = facing_offset(facing);
    if part == "head" {
        (pos.0 - dx, pos.1, pos.2 - dz)
    } else {
        (pos.0 + dx, pos.1, pos.2 + dz)
    }
}

/// Y coordinate of the other half of a double plant.
fn tall_plant_companion_y(y: i32, half: &str) -> i32 {
    if half == "upper" { y - 1 } else { y + 1 }
}

/// Returns `true` when `state` can be replaced by a newly placed block.
#[cfg_attr(not(test), allow(dead_code))]
fn is_replaceable_state(state: u16, regs: &Version26_3Registries) -> bool {
    regs.is_air_state(state) || regs.is_fluid_state(state)
}

/// Common vanilla soils that support vegetation, used when the provider does
/// not ship the `minecraft:supports_vegetation` block tag.
///
/// Covers the `#minecraft:substrate_overworld` members (dirt, mud, moss and
/// grass block families) plus farmland.
const COMMON_VEGETATION_SOILS: &[&str] = &[
    "minecraft:grass_block",
    "minecraft:dirt",
    "minecraft:coarse_dirt",
    "minecraft:rooted_dirt",
    "minecraft:podzol",
    "minecraft:mycelium",
    "minecraft:mud",
    "minecraft:muddy_mangrove_roots",
    "minecraft:moss_block",
    "minecraft:pale_moss_block",
    "minecraft:farmland",
];

/// Returns `true` when `block_name` is a member of block tag `tag_name`.
///
/// Members may be block names or nested `#tag` references. Returns `None` when
/// `tag_name` is not present in `tags`.
fn tag_contains(tags: &[TagDefinition], tag_name: &str, block_name: &str) -> Option<bool> {
    fn visit(tags: &[TagDefinition], tag_name: &str, block_name: &str, depth: u32) -> Option<bool> {
        if depth > 16 {
            return None;
        }
        let tag = tags.iter().find(|tag| tag.name == tag_name)?;
        for member in &tag.members {
            if member == block_name {
                return Some(true);
            }
            if let Some(nested) = member.strip_prefix('#')
                && visit(tags, nested, block_name, depth + 1) == Some(true)
            {
                return Some(true);
            }
        }
        Some(false)
    }
    visit(tags, tag_name, block_name, 0)
}

/// Returns `true` when the block `below` can support vegetation on top of it.
///
/// The provider's `minecraft:supports_vegetation` block tag is consulted when
/// available; common soils are recognised without tag data. Unknown states are
/// not supported.
fn supports_vegetation(below: u16, regs: &Version26_3Registries) -> bool {
    let Some(block) = regs.block_by_state(below) else {
        return false;
    };
    if COMMON_VEGETATION_SOILS.contains(&block.name.as_str()) {
        return true;
    }
    regs.provider()
        .block_tags()
        .ok()
        .and_then(|tags| tag_contains(&tags, "minecraft:supports_vegetation", &block.name))
        .unwrap_or(false)
}

/// Returns `true` when the block below `(x, y, z)` supports vegetation.
fn has_vegetation_support(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    regs: &Version26_3Registries,
) -> bool {
    if y <= MIN_WORLD_Y {
        return false;
    }
    supports_vegetation(world.get_block_in(dim, x, y - 1, z), regs)
}

/// Companion half resolved for a two-block block about to be placed.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum TwoBlockPlacement {
    /// The block occupies a single position.
    Single,
    /// The companion position is not replaceable or lacks ground support.
    Blocked,
    /// Companion half to place alongside the primary block.
    Companion {
        /// Companion world position.
        pos: (i32, i32, i32),
        /// Companion block state.
        state: u16,
    },
}

/// Resolves the companion half of a bed or double plant placed at `pos` with `state`.
///
/// Returns [`TwoBlockPlacement::Blocked`] when a bed's other half or a double
/// plant's upper half cannot be placed, so callers must leave the world untouched.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn two_block_companion(
    world: &mut WorldState,
    dim: DimensionId,
    pos: (i32, i32, i32),
    state: u16,
    regs: &Version26_3Registries,
) -> TwoBlockPlacement {
    if is_bed_state(state, regs) {
        let facing = regs.state_property(state, "facing").unwrap_or("north");
        let part = regs.state_property(state, "part").unwrap_or("foot");
        let companion_pos = bed_companion_pos(pos, part, facing);
        let existing = world.get_block_in(dim, companion_pos.0, companion_pos.1, companion_pos.2);
        if !is_replaceable_state(existing, regs) {
            return TwoBlockPlacement::Blocked;
        }
        let companion_part = if part == "head" { "foot" } else { "head" };
        let Some(companion_state) =
            regs.state_with_properties(state, &[("part", companion_part), ("occupied", "false")])
        else {
            return TwoBlockPlacement::Single;
        };
        return TwoBlockPlacement::Companion {
            pos: companion_pos,
            state: companion_state,
        };
    }
    if is_tall_plant_state(state, regs) {
        let half = regs.state_property(state, "half").unwrap_or("lower");
        let companion_pos = (pos.0, tall_plant_companion_y(pos.1, half), pos.2);
        let existing = world.get_block_in(dim, companion_pos.0, companion_pos.1, companion_pos.2);
        if !is_replaceable_state(existing, regs) {
            return TwoBlockPlacement::Blocked;
        }
        if half != "upper" && !has_vegetation_support(world, dim, pos.0, pos.1, pos.2, regs) {
            return TwoBlockPlacement::Blocked;
        }
        let companion_half = if half == "upper" { "lower" } else { "upper" };
        let Some(companion_state) = regs.state_with_properties(state, &[("half", companion_half)])
        else {
            return TwoBlockPlacement::Single;
        };
        return TwoBlockPlacement::Companion {
            pos: companion_pos,
            state: companion_state,
        };
    }
    TwoBlockPlacement::Single
}

/// Applies two-block placement orientation on top of generic orientation.
///
/// Beds become `part=foot` facing the player's look direction; double plants
/// become `half=lower`. Other blocks are returned unchanged.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn orient_two_block_placement(
    state: u16,
    yaw: f32,
    regs: &Version26_3Registries,
) -> u16 {
    if is_bed_state(state, regs) {
        let facing = horizontal_facing_from_yaw(yaw);
        return regs
            .state_with_properties(
                state,
                &[("facing", facing), ("part", "foot"), ("occupied", "false")],
            )
            .unwrap_or(state);
    }
    if is_tall_plant_state(state, regs) {
        return regs
            .state_with_properties(state, &[("half", "lower")])
            .unwrap_or(state);
    }
    state
}

/// Returns `true` when the two-block block at `(x, y, z)` lost its companion.
fn two_block_orphaned(
    world: &mut WorldState,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    state: u16,
    regs: &Version26_3Registries,
) -> bool {
    let Some(block) = regs.block_by_state(state) else {
        return false;
    };
    let name = block.name.as_str();
    if name.ends_with("_bed") {
        let facing = regs.state_property(state, "facing").unwrap_or("north");
        let part = regs.state_property(state, "part").unwrap_or("foot");
        let (px, py, pz) = bed_companion_pos((x, y, z), part, facing);
        let partner = world.get_block_in(dim, px, py, pz);
        return !(regs.block_by_state(partner).is_some_and(|b| b.name == name)
            && regs
                .state_property(partner, "part")
                .is_some_and(|partner_part| partner_part != part));
    }
    if is_tall_plant_state(state, regs) {
        let half = regs.state_property(state, "half").unwrap_or("lower");
        let partner = world.get_block_in(dim, x, tall_plant_companion_y(y, half), z);
        let paired = regs.block_by_state(partner).is_some_and(|b| b.name == name)
            && regs
                .state_property(partner, "half")
                .is_some_and(|partner_half| partner_half != half);
        if !paired {
            return true;
        }
        return half == "lower" && !has_vegetation_support(world, dim, x, y, z, regs);
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FluidKind {
    Water,
    Lava,
}

impl FluidKind {
    /// Spread delay from the active [`SimulationRules`] (spec R-A3).
    fn tick_delay(self, dim: DimensionId, rules: &SimulationRules) -> u64 {
        match (self, dim) {
            (Self::Water, _) => rules.fluid_water_tick_delay_ticks,
            (Self::Lava, DimensionId::Nether) => rules.fluid_lava_nether_tick_delay_ticks,
            (Self::Lava, _) => rules.fluid_lava_tick_delay_ticks,
        }
    }

    /// Horizontal level drop per block, via the shared fluid helper.
    fn level_step(self, dim: DimensionId) -> u8 {
        let helper = match self {
            Self::Water => fluids_fire_gravity::FluidKind::Water,
            Self::Lava => fluids_fire_gravity::FluidKind::Lava,
        };
        fluids_fire_gravity::flow_drop_per_block(helper, dim)
    }

    const fn max_flow_level(self, dim: DimensionId) -> u8 {
        match (self, dim) {
            (Self::Water, _) | (Self::Lava, DimensionId::Nether) => 7,
            (Self::Lava, _) => 6,
        }
    }

    fn state_range(self, regs: &Version26_3Registries) -> Option<(u16, u16)> {
        match self {
            Self::Water => Some((regs.blocks.water.min_state, regs.blocks.water.max_state)),
            Self::Lava => regs
                .blocks
                .lava
                .as_ref()
                .map(|b| (b.min_state, b.max_state)),
        }
    }

    fn state_for_level(self, level: u8, regs: &Version26_3Registries) -> Option<u16> {
        let (min, max) = self.state_range(regs)?;
        let st = min.saturating_add(u16::from(level));
        Some(st.min(max))
    }
}

/// Block name produced by a fluid interaction, if any.
fn fluid_interaction_block_name(
    interaction: fluids_fire_gravity::FluidInteraction,
) -> Option<&'static str> {
    use fluids_fire_gravity::FluidInteraction;
    match interaction {
        FluidInteraction::Obsidian => Some("minecraft:obsidian"),
        FluidInteraction::Cobblestone => Some("minecraft:cobblestone"),
        FluidInteraction::Stone => Some("minecraft:stone"),
        FluidInteraction::Basalt => Some("minecraft:basalt"),
        FluidInteraction::None => None,
    }
}

fn classify_fluid(state: u16, regs: &Version26_3Registries) -> Option<(FluidKind, u8)> {
    if state >= regs.blocks.water.min_state && state <= regs.blocks.water.max_state {
        return Some((
            FluidKind::Water,
            (state - regs.blocks.water.min_state).min(15) as u8,
        ));
    }
    if let Some(lava) = regs.blocks.lava.as_ref()
        && state >= lava.min_state
        && state <= lava.max_state
    {
        return Some((FluidKind::Lava, (state - lava.min_state).min(15) as u8));
    }
    None
}

/// Whether the balanced overload cap elapsed during this sim step.
/// `cap_ms == 0` (vanilla profile) never defers work.
fn sim_overload_exceeded(started: std::time::Instant, cap_ms: u32) -> bool {
    cap_ms > 0 && started.elapsed().as_millis() >= u128::from(cap_ms)
}

const MAX_SCHEDULED_PER_TICK: usize = 256;
const MAX_SCANNED_PER_TICK: usize = 4096;
const MAX_PENDING_SIM_TASKS: usize = 65_536;
const MAX_SUSPENDED_PER_CHUNK: usize = 512;
/// Bound on distinct quarantined Vanilla tick-type names kept for diagnostics.
const MAX_QUARANTINED_TICK_NAMES: usize = 64;

/// Outcome of importing one Vanilla Anvil `block_ticks` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadedTickOutcome {
    /// Mapped onto a [`SimAction`] and enqueued (duplicates merge).
    Scheduled,
    /// No simulation equivalent yet: counted and named, never run.
    Quarantined,
    /// Missing/invalid `x`/`y`/`z` fields or below the world floor.
    Malformed,
    /// Pending-task cap reached; the tick was dropped.
    QueueFull,
}

/// Aggregate counts of Vanilla `block_ticks` imports into a [`WorldSim`].
///
/// Quarantine is explicit: `quarantined` counts entries whose block type has
/// no simulation action yet, and `quarantined_names` records which types
/// (bounded by [`MAX_QUARANTINED_TICK_NAMES`]) so nothing is silently lost.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LoadedTickImportStats {
    /// Entries mapped and enqueued.
    pub scheduled: usize,
    /// Entries with no simulation equivalent.
    pub quarantined: usize,
    /// Entries with missing/invalid coordinates.
    pub malformed: usize,
    /// Entries dropped because the pending queue was full.
    pub queue_full: usize,
    /// Distinct quarantined tick-type names (sorted).
    pub quarantined_names: std::collections::BTreeSet<String>,
}

/// Optional chunk-level simulation ticket (for forced-loaded or temporary portal regions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimulationTicket {
    /// Target dimension.
    pub dimension: DimensionId,
    /// Ticket center chunk X.
    pub chunk_x: i32,
    /// Ticket center chunk Z.
    pub chunk_z: i32,
    /// Chebyshev chunk radius around `(chunk_x, chunk_z)`.
    pub radius: i32,
}

/// Player-centered and ticket-backed simulation regions, separated by dimension.
#[derive(Debug, Default, Clone)]
pub struct SimulationArea {
    centers: Vec<(DimensionId, i32, i32)>,
    radius: i32,
    tickets: Vec<SimulationTicket>,
    all_active: bool,
}

impl SimulationArea {
    /// Builds a simulation area from `radius` (in chunks) and player positions `(dim, x, z)`.
    pub fn new(radius: i32, players: impl IntoIterator<Item = (DimensionId, f64, f64)>) -> Self {
        let centers = players
            .into_iter()
            .filter_map(|(dim, x, z)| {
                if !x.is_finite() || !z.is_finite() {
                    return None;
                }
                Some((dim, (x / 16.0).floor() as i32, (z / 16.0).floor() as i32))
            })
            .collect();
        Self {
            centers,
            radius: radius.max(0),
            tickets: Vec::new(),
            all_active: false,
        }
    }

    /// Attaches explicit chunk-level simulation tickets to this area.
    #[must_use]
    #[allow(dead_code)]
    pub fn with_tickets(mut self, tickets: impl IntoIterator<Item = SimulationTicket>) -> Self {
        self.tickets.extend(tickets);
        self
    }

    /// Unbounded area used by legacy callers/tests that do not filter by players.
    #[must_use]
    pub fn all_active() -> Self {
        Self {
            all_active: true,
            ..Self::default()
        }
    }

    /// Returns `true` if no player centers or tickets are active.
    #[must_use]
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        !self.all_active && self.centers.is_empty() && self.tickets.is_empty()
    }

    /// Returns `true` if chunk `(cx, cz)` in `dim` is within the active simulation area.
    /// Does not load any chunks.
    #[must_use]
    pub fn contains_chunk(&self, dim: DimensionId, cx: i32, cz: i32) -> bool {
        if self.all_active {
            return true;
        }
        let in_player = self.centers.iter().any(|&(player_dim, px, pz)| {
            player_dim == dim
                && i64::from(cx).abs_diff(i64::from(px)) <= self.radius as u64
                && i64::from(cz).abs_diff(i64::from(pz)) <= self.radius as u64
        });
        if in_player {
            return true;
        }
        self.tickets.iter().any(|t| {
            let r = t.radius.max(0) as u64;
            t.dimension == dim
                && i64::from(cx).abs_diff(i64::from(t.chunk_x)) <= r
                && i64::from(cz).abs_diff(i64::from(t.chunk_z)) <= r
        })
    }

    /// Returns `true` if block `(x, z)` in `dim` lies inside an active simulation chunk.
    #[must_use]
    pub fn contains_block(&self, dim: DimensionId, x: i32, z: i32) -> bool {
        self.contains_chunk(dim, x.div_euclid(16), z.div_euclid(16))
    }

    /// Returns `true` if entity position `(x, z)` in `dim` lies inside an active simulation chunk.
    #[must_use]
    pub fn contains_pos(&self, dim: DimensionId, x: f64, z: f64) -> bool {
        if self.all_active {
            return true;
        }
        if !x.is_finite() || !z.is_finite() {
            return false;
        }
        self.contains_chunk(dim, (x / 16.0).floor() as i32, (z / 16.0).floor() as i32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SimAction {
    GravityFall,
    FluidSpread { depth: u8 },
    CropGrow,
    FireExtinguish,
    WireSupportCheck,
    FloorSupportCheck,
    WallSupportCheck,
    ButtonRelease,
    RepeaterTick,
    UpdateShape,
    PairUpdate,
    LeafDistanceUpdate,
    LeafDecay,
    ObserverTick,
    ComparatorTick,
    TorchTick,
}

impl SimAction {
    const fn kind_id(self) -> u8 {
        match self {
            Self::GravityFall => 0,
            Self::FluidSpread { .. } => 1,
            Self::CropGrow => 2,
            Self::FireExtinguish => 3,
            Self::WireSupportCheck => 4,
            Self::FloorSupportCheck => 5,
            Self::WallSupportCheck => 6,
            Self::ButtonRelease => 7,
            Self::RepeaterTick => 8,
            Self::UpdateShape => 9,
            Self::PairUpdate => 10,
            Self::LeafDistanceUpdate => 11,
            Self::LeafDecay => 12,
            Self::ObserverTick => 13,
            Self::ComparatorTick => 14,
            Self::TorchTick => 15,
        }
    }

    pub(crate) fn encode_tag(self) -> String {
        match self {
            Self::GravityFall => "gravity_fall".to_owned(),
            Self::FluidSpread { depth } => format!("fluid_spread:{depth}"),
            Self::CropGrow => "crop_grow".to_owned(),
            Self::FireExtinguish => "fire_extinguish".to_owned(),
            Self::WireSupportCheck => "wire_support_check".to_owned(),
            Self::FloorSupportCheck => "floor_support_check".to_owned(),
            Self::WallSupportCheck => "wall_support_check".to_owned(),
            Self::ButtonRelease => "button_release".to_owned(),
            Self::RepeaterTick => "repeater_tick".to_owned(),
            Self::UpdateShape => "update_shape".to_owned(),
            Self::PairUpdate => "pair_update".to_owned(),
            Self::LeafDistanceUpdate => "leaf_distance_update".to_owned(),
            Self::LeafDecay => "leaf_decay".to_owned(),
            Self::ObserverTick => "observer_tick".to_owned(),
            Self::ComparatorTick => "comparator_tick".to_owned(),
            Self::TorchTick => "torch_tick".to_owned(),
        }
    }

    pub(crate) fn decode_tag(tag: &str) -> Option<Self> {
        if let Some(rest) = tag.strip_prefix("fluid_spread:") {
            return rest
                .parse::<u8>()
                .ok()
                .map(|depth| Self::FluidSpread { depth });
        }
        match tag {
            "gravity_fall" => Some(Self::GravityFall),
            "crop_grow" => Some(Self::CropGrow),
            "fire_extinguish" => Some(Self::FireExtinguish),
            "wire_support_check" => Some(Self::WireSupportCheck),
            "floor_support_check" => Some(Self::FloorSupportCheck),
            "wall_support_check" => Some(Self::WallSupportCheck),
            "button_release" => Some(Self::ButtonRelease),
            "repeater_tick" => Some(Self::RepeaterTick),
            "update_shape" => Some(Self::UpdateShape),
            "pair_update" => Some(Self::PairUpdate),
            "leaf_distance_update" => Some(Self::LeafDistanceUpdate),
            "leaf_decay" => Some(Self::LeafDecay),
            "observer_tick" => Some(Self::ObserverTick),
            "comparator_tick" => Some(Self::ComparatorTick),
            "torch_tick" => Some(Self::TorchTick),
            _ => None,
        }
    }

    /// Maps a Vanilla Anvil `block_ticks` block resource name
    /// (`minecraft:water`, `minecraft:repeater`, …) onto the scheduled
    /// action that re-runs it.
    ///
    /// Only tick types this simulation can actually execute are mapped;
    /// everything else returns `None` so importers quarantine it with a
    /// counted name ([`LoadedTickImportStats`]) instead of silently
    /// dropping it.
    pub(crate) fn from_vanilla_block_name(name: &str) -> Option<Self> {
        let short = name.strip_prefix("minecraft:").unwrap_or(name);
        Some(match short {
            "water" | "flowing_water" | "lava" | "flowing_lava" => Self::FluidSpread { depth: 0 },
            "sand" | "red_sand" | "gravel" | "dragon_egg" | "anvil" | "chipped_anvil"
            | "damaged_anvil" | "suspicious_sand" | "suspicious_gravel" => Self::GravityFall,
            "repeater" => Self::RepeaterTick,
            "comparator" => Self::ComparatorTick,
            "observer" => Self::ObserverTick,
            "torch" | "redstone_torch" | "soul_torch" => Self::TorchTick,
            "fire" | "soul_fire" => Self::FireExtinguish,
            "redstone_wire" => Self::WireSupportCheck,
            "wheat" => Self::CropGrow,
            _ if short.ends_with("_button") => Self::ButtonRelease,
            _ if short.ends_with("_concrete_powder") => Self::GravityFall,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct ScheduledEntry {
    due_tick: u64,
    dim: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    action: SimAction,
}

type SimQueue = BTreeMap<u64, VecDeque<(DimensionId, i32, i32, i32, SimAction)>>;
type SuspendedSimQueue = HashMap<(DimensionId, i32, i32), VecDeque<(i32, i32, i32, SimAction)>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedScheduledTask {
    #[serde(default)]
    dimension: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    delay: u64,
    action: SimAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedSuspendedTask {
    #[serde(default)]
    dimension: DimensionId,
    x: i32,
    y: i32,
    z: i32,
    action: SimAction,
}

/// Atomic persistence snapshot for [`WorldSim`] (`world/sim_queue.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SimSnapshot {
    #[serde(default)]
    scheduled: Vec<SavedScheduledTask>,
    #[serde(default)]
    suspended: Vec<SavedSuspendedTask>,
    #[serde(default)]
    falling_blocks: Vec<FallingBlockEntity>,
}

/// Maximum number of active falling-block entities per world.
pub const MAX_FALLING_BLOCKS: usize = 256;

/// Server-side falling block entity (`minecraft:falling_block`, entity type `52`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FallingBlockEntity {
    /// Network entity ID.
    pub entity_id: i32,
    /// Entity UUID.
    pub uuid: uuid::Uuid,
    /// Dimension of the falling block.
    pub dim: DimensionId,
    /// World X coordinate.
    pub x: f64,
    /// World Y coordinate.
    pub y: f64,
    /// World Z coordinate.
    pub z: f64,
    /// Vertical velocity (blocks/tick).
    pub vy: f64,
    /// Block state ID carried by this falling block.
    pub block_state: u16,
    /// Age in ticks since spawn.
    pub age_ticks: u32,
}

/// Deterministic scheduled-tick simulation engine for world blocks.
#[derive(Debug, Default)]
pub struct WorldSim {
    queue: SimQueue,
    suspended: SuspendedSimQueue,
    pending_keys: HashSet<(DimensionId, i32, i32, i32, u8)>,
    total_pending: usize,
    dirty: bool,
    revision: u64,
    /// Active falling-block entities.
    pub falling_blocks: Vec<FallingBlockEntity>,
    next_falling_entity_id: i32,
    pending_block_drops: Vec<(DimensionId, i32, i32, i32, i32)>,
    last_tick: u64,
    /// Active rule catalogue (from `simulation_profile`; balanced default).
    rules: SimulationRules,
    /// Registered hopper positions with their transfer cooldown state.
    hopper_states: HashMap<(DimensionId, i32, i32, i32), mechanics::HopperState>,
    /// Redstone-torch burnout bookkeeping per torch position.
    torch_burnout: HashMap<(DimensionId, i32, i32, i32), mechanics::TorchBurnoutState>,
    /// Cached comparator container signals keyed by container position,
    /// refreshed by the net tick loop from the `ContainerStore` (the
    /// scheduled `ComparatorTick` path has no store access). Absent
    /// entries read as empty containers, matching pre-plumbing behaviour.
    container_signals: HashMap<(DimensionId, i32, i32, i32), u8>,
    /// Counted outcomes of Vanilla `block_ticks` imports (see
    /// [`Self::schedule_loaded_vanilla_tick`]).
    loaded_tick_stats: LoadedTickImportStats,
}

impl WorldSim {
    /// Applies the rule catalogue for the configured `simulation_profile`.
    /// Called once at startup (after `sim_queue.json` load) by `ServerState`;
    /// tests use the balanced default via `WorldSim::default()`.
    pub fn set_rules(&mut self, rules: SimulationRules) {
        self.rules = rules;
    }

    /// Active rule catalogue.
    #[must_use]
    pub fn rules(&self) -> SimulationRules {
        self.rules
    }

    /// Caches one container's comparator signal for scheduled
    /// `ComparatorTick` refreshes. The net tick loop owns the
    /// `ContainerStore`; coordinator TODO (net/tick): call this (or
    /// [`Self::refresh_container_signal_cache`]) when chest contents
    /// change, then scheduled comparator ticks read real fullness
    /// instead of the legacy empty-container `0`.
    pub fn set_container_signal(&mut self, dim: DimensionId, x: i32, y: i32, z: i32, signal: u8) {
        self.container_signals
            .insert((dim, x, y, z), signal.min(15));
    }

    /// Cached comparator signal for a container cell (`0` when absent).
    #[must_use]
    pub fn container_signal(&self, dim: DimensionId, x: i32, y: i32, z: i32) -> u8 {
        self.container_signals
            .get(&(dim, x, y, z))
            .copied()
            .unwrap_or(0)
    }

    /// Rebuilds the whole signal cache from a `ContainerStore` snapshot
    /// (chests only; furnace/brewing stores are separate and not yet
    /// plumbed). Snapshot cost is O(chests * slots); prefer
    /// [`Self::set_container_signal`] per changed chest per tick.
    pub fn refresh_container_signal_cache(
        &mut self,
        containers: &crate::world::containers::ContainerStore,
    ) {
        self.container_signals.clear();
        for (dim, x, y, z, slots, _) in containers.all_chests() {
            let signal = container_comparator_signal_from_slots(&slots);
            self.container_signals.insert((dim, x, y, z), signal);
        }
    }

    /// Drops all cached container signals (containers read empty again).
    pub fn clear_container_signals(&mut self) {
        self.container_signals.clear();
    }

    /// Comparator refresh with live container fullness: back/side cells
    /// holding container blocks read their signal from `containers`
    /// (chest store) instead of the legacy empty `0`. When no relevant
    /// cell is a container this is exactly [`Self::refresh_comparator_in`].
    /// Lock order matches `tick_hoppers`: world -> sim -> containers.
    pub fn refresh_comparator_in_with_containers(
        &mut self,
        world: &mut WorldState,
        containers: &mut crate::world::containers::ContainerStore,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
    ) -> Vec<(i32, i32, i32, u16)> {
        self.refresh_comparator_with_signals(world, dim, x, y, z, |d, cx, cy, cz| {
            containers
                .get_chest_mut_in(d, cx, cy, cz)
                .map_or(0, |slots| container_comparator_signal_from_slots(slots))
        })
    }

    /// `refresh_comparator_in_with_containers` core with an explicit
    /// per-cell signal lookup (live store or the cached-signal map).
    fn refresh_comparator_with_signals(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        mut signal_at: impl FnMut(DimensionId, i32, i32, i32) -> u8,
    ) -> Vec<(i32, i32, i32, u16)> {
        let regs = std::sync::Arc::clone(world.registries());
        let state = world.get_block_in(dim, x, y, z);
        let Some((facing, subtract, powered)) = comparator_info_with(state, &regs) else {
            return Vec::new();
        };
        let (bdx, bdz) = repeater_back_dir(facing);
        let (fdx, fdz) = repeater_front_dir(facing);
        let back = (x + bdx, y, z + bdz);
        let sides = [(x + fdz, y, z - fdx), (x - fdz, y, z + fdx)];
        // Same container block list the legacy path recognised (but
        // read as empty); only chest contents are actually stored in
        // the `ContainerStore` today.
        const CONTAINER_BLOCKS: &[&str] = &[
            "minecraft:chest",
            "minecraft:trapped_chest",
            "minecraft:barrel",
            "minecraft:furnace",
            "minecraft:blast_furnace",
            "minecraft:smoker",
            "minecraft:hopper",
            "minecraft:dropper",
            "minecraft:dispenser",
            "minecraft:brewing_stand",
            "minecraft:crafter",
        ];
        let is_container = |world: &mut WorldState, pos: (i32, i32, i32)| {
            regs.block_by_state(world.get_block_in(dim, pos.0, pos.1, pos.2))
                .is_some_and(|b| CONTAINER_BLOCKS.contains(&b.name.as_str()))
        };
        if !is_container(world, back) && !sides.iter().any(|&s| is_container(world, s)) {
            return self.refresh_comparator_in(world, dim, x, y, z);
        }
        let output = {
            let mut input_at = |pos: (i32, i32, i32), toward_x: i32, toward_z: i32| -> u8 {
                if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&pos.1) {
                    return 0;
                }
                let cell_state = world.get_block_in(dim, pos.0, pos.1, pos.2);
                if let Some(wire) = RedstoneWireState::from_state_id_with(cell_state, &regs) {
                    return wire.power;
                }
                if is_container(world, pos) {
                    return signal_at(dim, pos.0, pos.1, pos.2);
                }
                if is_block_strongly_powered_at(world, dim, pos.0, pos.1, pos.2, &regs)
                    || powers_neighbor_with(cell_state, toward_x, 0, toward_z, &regs)
                {
                    return 15;
                }
                0
            };
            let back_signal = input_at(back, -bdx, -bdz);
            let side_max = sides
                .iter()
                .map(|&(sx, _, sz)| input_at((sx, y, sz), x - sx, z - sz))
                .max()
                .unwrap_or(0);
            mechanics::evaluate_comparator(
                back_signal,
                side_max,
                if subtract {
                    mechanics::ComparatorMode::Subtract
                } else {
                    mechanics::ComparatorMode::Compare
                },
            )
        };
        let want = output > 0;
        let mut updates = Vec::new();
        if want != powered {
            let Some(next) = regs
                .state_with_properties(state, &[("powered", if want { "true" } else { "false" })])
            else {
                // Property-unaware registries: fall back to the legacy
                // refresh (empty-container read) rather than guessing.
                return self.refresh_comparator_in(world, dim, x, y, z);
            };
            if next != state && world.set_block_in(dim, x, y, z, next) {
                updates.push((x, y, z, next));
            }
        }
        updates.extend(self.update_redstone_around_in(world, dim, x + fdx, y, z + fdz));
        updates
    }
}

impl WorldSim {
    /// Schedules a simulation tick for `(x, y, z)` and its immediate 6 neighbors in `dim`.
    pub fn on_block_changed_in(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        cur_tick: u64,
    ) {
        self.last_tick = cur_tick;
        let coords = [
            (x, y, z),
            (x, y + 1, z),
            (x, y - 1, z),
            (x + 1, y, z),
            (x - 1, y, z),
            (x, y, z + 1),
            (x, y, z - 1),
        ];
        for (bx, by, bz) in coords {
            if by < MIN_WORLD_Y {
                continue;
            }
            let regs = std::sync::Arc::clone(world.registries());
            let state = world.get_block_in(dim, bx, by, bz);
            if is_two_block_state(state, &regs) {
                self.push(ScheduledEntry {
                    due_tick: cur_tick.saturating_add(1),
                    dim,
                    x: bx,
                    y: by,
                    z: bz,
                    action: SimAction::PairUpdate,
                });
            }
            if is_leaves_state(state, &regs) || is_log_or_wood_state(state, &regs) {
                self.push(ScheduledEntry {
                    due_tick: cur_tick.saturating_add(1),
                    dim,
                    x: bx,
                    y: by,
                    z: bz,
                    action: SimAction::LeafDistanceUpdate,
                });
            }
            let fire_state = regs.blocks.fire.default_state;
            let wheat_min = regs.blocks.wheat.min_state;
            let wheat_max = regs.blocks.wheat.max_state;
            if let Some((fluid, level)) = classify_fluid(state, &regs) {
                self.push(ScheduledEntry {
                    due_tick: cur_tick.saturating_add(fluid.tick_delay(dim, &self.rules)),
                    dim,
                    x: bx,
                    y: by,
                    z: bz,
                    action: SimAction::FluidSpread { depth: level },
                });
            } else {
                match state {
                    s if is_redstone_wire_with(s, &regs) => {
                        self.push(ScheduledEntry {
                            due_tick: cur_tick.saturating_add(1),
                            dim,
                            x: bx,
                            y: by,
                            z: bz,
                            action: SimAction::WireSupportCheck,
                        });
                    }
                    s if floor_dependent_item_with(s, &regs).is_some() => {
                        self.push(ScheduledEntry {
                            due_tick: cur_tick.saturating_add(1),
                            dim,
                            x: bx,
                            y: by,
                            z: bz,
                            action: SimAction::FloorSupportCheck,
                        });
                    }
                    s if wall_torch_support_offset_and_item_with(s, &regs).is_some() => {
                        self.push(ScheduledEntry {
                            due_tick: cur_tick.saturating_add(1),
                            dim,
                            x: bx,
                            y: by,
                            z: bz,
                            action: SimAction::WallSupportCheck,
                        });
                    }
                    s if is_gravity_block(s, &regs) => {
                        if by > MIN_WORLD_Y
                            && is_fall_through(world.get_block_in(dim, bx, by - 1, bz), &regs)
                        {
                            self.push(ScheduledEntry {
                                due_tick: cur_tick + 2,
                                dim,
                                x: bx,
                                y: by,
                                z: bz,
                                action: SimAction::GravityFall,
                            });
                        }
                    }
                    s if s == fire_state => {
                        let below_air =
                            by > MIN_WORLD_Y && world.get_block_in(dim, bx, by - 1, bz) == 0;
                        if below_air || (by > MIN_WORLD_Y && self.rules.fire_spread_enabled) {
                            self.push(ScheduledEntry {
                                due_tick: cur_tick
                                    + if self.rules.fire_spread_enabled { 1 } else { 3 },
                                dim,
                                x: bx,
                                y: by,
                                z: bz,
                                action: SimAction::FireExtinguish,
                            });
                        }
                    }
                    s if (wheat_min..wheat_max).contains(&s) => {
                        self.push(ScheduledEntry {
                            due_tick: cur_tick + 20,
                            dim,
                            x: bx,
                            y: by,
                            z: bz,
                            action: SimAction::CropGrow,
                        });
                    }
                    s if block_shapes::is_shape_sensitive(s, &regs) => {
                        self.push(ScheduledEntry {
                            due_tick: cur_tick.saturating_add(1),
                            dim,
                            x: bx,
                            y: by,
                            z: bz,
                            action: SimAction::UpdateShape,
                        });
                    }
                    _ => {}
                }
            }
            if let Some((delay, _, _, _)) = repeater_info_with(state, &regs) {
                self.push(ScheduledEntry {
                    due_tick: cur_tick
                        .saturating_add(u64::from(mechanics::repeater_delay_ticks(delay)) * 2),
                    dim,
                    x: bx,
                    y: by,
                    z: bz,
                    action: SimAction::RepeaterTick,
                });
            }
            // Observer pulses when the changed centre block is the cell it watches.
            if (bx, by, bz) != (x, y, z)
                && let Some((facing, _)) = observer_info_with(state, &regs)
            {
                let (dx, dy, dz) = observer_front_offset(facing);
                if (bx + dx, by + dy, bz + dz) == (x, y, z) {
                    self.push(ScheduledEntry {
                        due_tick: cur_tick.saturating_add(1),
                        dim,
                        x: bx,
                        y: by,
                        z: bz,
                        action: SimAction::ObserverTick,
                    });
                }
            }
            let manhattan = (bx - x).abs() + (by - y).abs() + (bz - z).abs();
            if manhattan == 1 && comparator_info_with(state, &regs).is_some() {
                self.push(ScheduledEntry {
                    due_tick: cur_tick.saturating_add(1),
                    dim,
                    x: bx,
                    y: by,
                    z: bz,
                    action: SimAction::ComparatorTick,
                });
            }
            if manhattan <= 1 && is_redstone_torch_with(state, &regs) {
                self.push(ScheduledEntry {
                    due_tick: cur_tick.saturating_add(1),
                    dim,
                    x: bx,
                    y: by,
                    z: bz,
                    action: SimAction::TorchTick,
                });
            }
            if regs
                .block_by_state(state)
                .is_some_and(|b| b.name == "minecraft:hopper")
            {
                self.hopper_states.entry((dim, bx, by, bz)).or_default();
            }
        }
    }

    /// Overworld wrapper for [`Self::on_block_changed_in`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn on_block_changed(
        &mut self,
        world: &mut WorldState,
        x: i32,
        y: i32,
        z: i32,
        cur_tick: u64,
    ) {
        self.on_block_changed_in(world, DimensionId::Overworld, x, y, z, cur_tick);
    }

    fn push(&mut self, entry: ScheduledEntry) {
        if self.total_pending >= MAX_PENDING_SIM_TASKS {
            return;
        }
        let key = (entry.dim, entry.x, entry.y, entry.z, entry.action.kind_id());
        if !self.pending_keys.insert(key) {
            return;
        }
        self.total_pending += 1;
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        self.queue.entry(entry.due_tick).or_default().push_back((
            entry.dim,
            entry.x,
            entry.y,
            entry.z,
            entry.action,
        ));
    }

    /// Loads `<world_dir>/sim_queue.json` if present, quarantining corrupt files safely.
    #[must_use]
    pub fn load_from_dir(world_dir: &Path) -> Self {
        let path = world_dir.join("sim_queue.json");
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let snap = match serde_json::from_str::<SimSnapshot>(&raw) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "corrupt sim_queue.json quarantined"
                );
                let _ = std::fs::rename(&path, world_dir.join("sim_queue.json.corrupt"));
                return Self::default();
            }
        };
        let mut sim = Self::default();
        for task in snap.scheduled {
            if sim.total_pending >= MAX_PENDING_SIM_TASKS || task.y < MIN_WORLD_Y {
                continue;
            }
            let key = (
                task.dimension,
                task.x,
                task.y,
                task.z,
                task.action.kind_id(),
            );
            if !sim.pending_keys.insert(key) {
                continue;
            }
            sim.total_pending += 1;
            sim.queue.entry(task.delay).or_default().push_back((
                task.dimension,
                task.x,
                task.y,
                task.z,
                task.action,
            ));
        }
        for task in snap.suspended {
            if sim.total_pending >= MAX_PENDING_SIM_TASKS || task.y < MIN_WORLD_Y {
                continue;
            }
            let chunk_key = (task.dimension, task.x.div_euclid(16), task.z.div_euclid(16));
            let bucket = sim.suspended.entry(chunk_key).or_default();
            if bucket.len() >= MAX_SUSPENDED_PER_CHUNK {
                continue;
            }
            let key = (
                task.dimension,
                task.x,
                task.y,
                task.z,
                task.action.kind_id(),
            );
            if !sim.pending_keys.insert(key) {
                continue;
            }
            sim.total_pending += 1;
            bucket.push_back((task.x, task.y, task.z, task.action));
        }
        sim.falling_blocks = snap.falling_blocks;
        if let Some(max_id) = sim
            .falling_blocks
            .iter()
            .filter_map(|fb| fb.entity_id.checked_sub(900_000))
            .max()
        {
            sim.next_falling_entity_id = max_id.saturating_add(1);
        }
        sim
    }

    /// Snapshots pending and suspended simulation tasks if dirty since last save.
    #[must_use]
    pub fn snapshot_if_dirty(&self, cur_tick: u64) -> Option<(u64, SimSnapshot)> {
        if !self.dirty && self.falling_blocks.is_empty() {
            return None;
        }
        let mut scheduled = Vec::new();
        for (&due_tick, bucket) in &self.queue {
            let delay = due_tick.saturating_sub(cur_tick);
            for &(dimension, x, y, z, action) in bucket {
                scheduled.push(SavedScheduledTask {
                    dimension,
                    x,
                    y,
                    z,
                    delay,
                    action,
                });
            }
        }
        let mut suspended = Vec::new();
        for (&(dimension, _, _), bucket) in &self.suspended {
            for &(x, y, z, action) in bucket {
                suspended.push(SavedSuspendedTask {
                    dimension,
                    x,
                    y,
                    z,
                    action,
                });
            }
        }
        Some((
            self.revision,
            SimSnapshot {
                scheduled,
                suspended,
                falling_blocks: self.falling_blocks.clone(),
            },
        ))
    }

    /// Clears the dirty flag after save succeeds only if no newer mutation occurred.
    pub fn mark_saved(&mut self, expected_rev: u64) {
        if self.revision == expected_rev {
            self.dirty = false;
        }
    }

    /// Returns all pending and suspended block ticks `(dim, x, y, z, delay, action)`.
    #[must_use]
    pub(crate) fn all_pending_ticks(
        &self,
        cur_tick: u64,
    ) -> Vec<(DimensionId, i32, i32, i32, u64, SimAction)> {
        let mut out = Vec::new();
        for (&due_tick, bucket) in &self.queue {
            let delay = due_tick.saturating_sub(cur_tick);
            for &(dim, x, y, z, action) in bucket {
                out.push((dim, x, y, z, delay, action));
            }
        }
        for (&(dim, _, _), bucket) in &self.suspended {
            for &(x, y, z, action) in bucket {
                out.push((dim, x, y, z, 1, action));
            }
        }
        out
    }

    /// Imports one Vanilla Anvil `block_ticks` compound (`i` block name,
    /// `x`/`y`/`z` position, `t` delay, optional RadByte `rad_action`).
    ///
    /// Every entry ends in a counted [`LoadedTickOutcome`]: unsupported
    /// block types are quarantined with their names in
    /// [`Self::loaded_tick_import_stats`] instead of being silently
    /// dropped, and a RadByte `rad_action` tag wins over the Vanilla name
    /// mapping when it decodes.
    pub fn schedule_loaded_vanilla_tick(
        &mut self,
        dim: DimensionId,
        map: &BTreeMap<String, rad_core::nbt::NbtTag>,
    ) -> LoadedTickOutcome {
        let (
            Some(rad_core::nbt::NbtTag::Int(x)),
            Some(rad_core::nbt::NbtTag::Int(y)),
            Some(rad_core::nbt::NbtTag::Int(z)),
        ) = (map.get("x"), map.get("y"), map.get("z"))
        else {
            self.loaded_tick_stats.malformed += 1;
            return LoadedTickOutcome::Malformed;
        };
        if *y < MIN_WORLD_Y {
            self.loaded_tick_stats.malformed += 1;
            return LoadedTickOutcome::Malformed;
        }
        let delay = match map.get("t") {
            Some(rad_core::nbt::NbtTag::Int(t)) => (*t).max(1) as u64,
            _ => 1,
        };
        let action = match map.get("rad_action") {
            Some(rad_core::nbt::NbtTag::String(tag)) => SimAction::decode_tag(tag),
            _ => None,
        }
        .or_else(|| match map.get("i") {
            Some(rad_core::nbt::NbtTag::String(name)) => SimAction::from_vanilla_block_name(name),
            _ => None,
        });
        let Some(action) = action else {
            let name = match map.get("i") {
                Some(rad_core::nbt::NbtTag::String(name)) => name.clone(),
                _ => "<missing>".to_owned(),
            };
            self.loaded_tick_stats.quarantined += 1;
            if self.loaded_tick_stats.quarantined_names.len() < MAX_QUARANTINED_TICK_NAMES {
                self.loaded_tick_stats.quarantined_names.insert(name);
            }
            return LoadedTickOutcome::Quarantined;
        };
        if self.total_pending >= MAX_PENDING_SIM_TASKS {
            self.loaded_tick_stats.queue_full += 1;
            return LoadedTickOutcome::QueueFull;
        }
        self.schedule_loaded_tick(dim, *x, *y, *z, delay, action);
        self.loaded_tick_stats.scheduled += 1;
        LoadedTickOutcome::Scheduled
    }

    /// Counted outcomes of Vanilla `block_ticks` imports so far.
    #[must_use]
    pub fn loaded_tick_import_stats(&self) -> &LoadedTickImportStats {
        &self.loaded_tick_stats
    }

    /// Resets [`Self::loaded_tick_import_stats`] (e.g. after a chunk-load batch).
    pub fn clear_loaded_tick_import_stats(&mut self) {
        self.loaded_tick_stats = LoadedTickImportStats::default();
    }

    /// Enqueues a block tick loaded from Vanilla Anvil `block_ticks` without dirtying.
    pub(crate) fn schedule_loaded_tick(
        &mut self,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        delay: u64,
        action: SimAction,
    ) {
        if self.total_pending >= MAX_PENDING_SIM_TASKS {
            return;
        }
        let key = (dim, x, y, z, action.kind_id());
        if self.pending_keys.insert(key) {
            let due_tick = self.last_tick.saturating_add(delay.max(1));
            self.queue
                .entry(due_tick)
                .or_default()
                .push_back((dim, x, y, z, action));
            self.total_pending += 1;
        }
    }

    /// Atomically writes `world/sim_queue.json`, or removes it when empty.
    pub fn write_snapshot_atomic(world_dir: &Path, snap: &SimSnapshot) -> std::io::Result<()> {
        let path = world_dir.join("sim_queue.json");
        if snap.scheduled.is_empty() && snap.suspended.is_empty() && snap.falling_blocks.is_empty()
        {
            if path.exists() {
                let _ = std::fs::remove_file(&path);
            }
            return Ok(());
        }
        std::fs::create_dir_all(world_dir)?;
        let tmp = world_dir.join(format!("sim_queue.json.{}.tmp", std::process::id()));
        let json = serde_json::to_string_pretty(snap)
            .map_err(|e| std::io::Error::other(format!("sim_queue serialize failed: {e}")))?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Returns total number of pending (queued + suspended) tasks.
    #[cfg(test)]
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.total_pending
    }

    /// Returns number of tasks currently suspended outside active simulation areas.
    #[cfg(test)]
    #[must_use]
    pub fn suspended_count(&self) -> usize {
        self.suspended.values().map(VecDeque::len).sum()
    }

    /// Executes all scheduled updates due at or before `cur_tick` (all chunks active).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn step(
        &mut self,
        world: &mut WorldState,
        cur_tick: u64,
    ) -> Vec<(DimensionId, i32, i32, i32, u16)> {
        self.step_in_area(world, cur_tick, &SimulationArea::all_active())
    }

    /// Executes due scheduled updates within `area`, suspending inactive chunks without
    /// loading them and without letting deferred tasks starve active chunks.
    pub fn step_in_area(
        &mut self,
        world: &mut WorldState,
        cur_tick: u64,
        area: &SimulationArea,
    ) -> Vec<(DimensionId, i32, i32, i32, u16)> {
        self.last_tick = cur_tick;
        // Resume suspended chunks that have entered the active simulation area.
        let active_chunks: Vec<(DimensionId, i32, i32)> = self
            .suspended
            .keys()
            .copied()
            .filter(|&(dim, cx, cz)| area.contains_chunk(dim, cx, cz))
            .collect();
        if !active_chunks.is_empty() {
            let bucket = self.queue.entry(cur_tick).or_default();
            for chunk_key in active_chunks {
                if let Some(tasks) = self.suspended.remove(&chunk_key) {
                    for (x, y, z, action) in tasks {
                        bucket.push_back((chunk_key.0, x, y, z, action));
                    }
                    self.dirty = true;
                    self.revision = self.revision.wrapping_add(1);
                }
            }
        }

        let mut updates = Vec::new();
        let mut active_processed = 0usize;
        let mut scanned = 0usize;
        // Balanced overload cap (SimulationRules::overload_tick_cap_ms):
        // optional scheduled work past the cap is deferred to the next tick
        // (tasks stay queued) instead of overrunning the tick budget.
        let overload_started = std::time::Instant::now();
        let overload_cap = self.rules.overload_tick_cap_ms;
        let mut overloaded = false;

        while active_processed < MAX_SCHEDULED_PER_TICK && scanned < MAX_SCANNED_PER_TICK {
            let Some(&first_tick) = self.queue.keys().next() else {
                break;
            };
            if first_tick > cur_tick {
                break;
            }
            let Some(mut bucket) = self.queue.remove(&first_tick) else {
                break;
            };
            while let Some((dim, x, y, z, action)) = bucket.pop_front() {
                if sim_overload_exceeded(overload_started, overload_cap) {
                    bucket.push_front((dim, x, y, z, action));
                    overloaded = true;
                    break;
                }
                scanned += 1;
                if !area.contains_block(dim, x, z) {
                    let chunk_key = (dim, x.div_euclid(16), z.div_euclid(16));
                    let sus_bucket = self.suspended.entry(chunk_key).or_default();
                    if sus_bucket.len() < MAX_SUSPENDED_PER_CHUNK {
                        sus_bucket.push_back((x, y, z, action));
                    } else {
                        self.pending_keys.remove(&(dim, x, y, z, action.kind_id()));
                        self.total_pending = self.total_pending.saturating_sub(1);
                    }
                    self.dirty = true;
                    self.revision = self.revision.wrapping_add(1);
                    if scanned >= MAX_SCANNED_PER_TICK {
                        break;
                    }
                    continue;
                }

                self.pending_keys.remove(&(dim, x, y, z, action.kind_id()));
                self.total_pending = self.total_pending.saturating_sub(1);
                self.dirty = true;
                self.revision = self.revision.wrapping_add(1);
                active_processed += 1;
                match action {
                    SimAction::GravityFall => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let cur = world.get_block_in(dim, x, y, z);
                        let below = world.get_block_in(dim, x, y - 1, z);
                        if is_gravity_block(cur, &regs)
                            && y > MIN_WORLD_Y
                            && is_fall_through(below, &regs)
                            && self.falling_blocks.len() < MAX_FALLING_BLOCKS
                            && world.set_block_in(dim, x, y, z, 0)
                        {
                            updates.push((dim, x, y, z, 0));
                            self.next_falling_entity_id =
                                self.next_falling_entity_id.wrapping_sub(1).min(-100_000);
                            let entity_id = self.next_falling_entity_id;
                            self.falling_blocks.push(FallingBlockEntity {
                                entity_id,
                                uuid: uuid::Uuid::from_u128(
                                    (entity_id as u32 as u128)
                                        | 0x4641_4c4c_424c_4b00_0000_0000_0000_0000_u128,
                                ),
                                dim,
                                x: f64::from(x) + 0.5,
                                y: f64::from(y),
                                z: f64::from(z) + 0.5,
                                vy: 0.0,
                                block_state: cur,
                                age_ticks: 0,
                            });
                            self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                        }
                    }
                    SimAction::FluidSpread { depth: _ } => {
                        self.step_fluid_spread(world, dim, x, y, z, cur_tick, &mut updates);
                    }
                    SimAction::CropGrow => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let wheat_min = regs.blocks.wheat.min_state;
                        let wheat_max = regs.blocks.wheat.max_state;
                        let cur = world.get_block_in(dim, x, y, z);
                        if (wheat_min..wheat_max).contains(&cur)
                            && world.set_block_in(dim, x, y, z, cur + 1)
                        {
                            updates.push((dim, x, y, z, cur + 1));
                            if cur + 1 < wheat_max {
                                self.push(ScheduledEntry {
                                    due_tick: cur_tick + 20,
                                    dim,
                                    x,
                                    y,
                                    z,
                                    action: SimAction::CropGrow,
                                });
                            }
                        }
                    }
                    SimAction::FireExtinguish => {
                        self.step_fire_tick(world, dim, x, y, z, cur_tick, &mut updates);
                    }
                    SimAction::ObserverTick => {
                        updates.extend(
                            self.tick_observer_in(world, dim, x, y, z, cur_tick)
                                .into_iter()
                                .map(|(bx, by, bz, s)| (dim, bx, by, bz, s)),
                        );
                    }
                    SimAction::ComparatorTick => {
                        // Scheduled refreshes use the container signals
                        // cached by the net tick loop (see
                        // `set_container_signal`); with none cached this
                        // is exactly the legacy empty-container read.
                        // The cache is taken out for the call (the
                        // refresh never writes it) and restored after.
                        let cached = std::mem::take(&mut self.container_signals);
                        let refreshed = self.refresh_comparator_with_signals(
                            world,
                            dim,
                            x,
                            y,
                            z,
                            |d, cx, cy, cz| cached.get(&(d, cx, cy, cz)).copied().unwrap_or(0),
                        );
                        // Preserve any signals set re-entrantly during the
                        // refresh (none today) by merging the cache back.
                        for (key, signal) in cached {
                            self.container_signals.entry(key).or_insert(signal);
                        }
                        updates.extend(
                            refreshed
                                .into_iter()
                                .map(|(bx, by, bz, s)| (dim, bx, by, bz, s)),
                        );
                    }
                    SimAction::TorchTick => {
                        updates.extend(
                            self.refresh_redstone_torch_in(world, dim, x, y, z, cur_tick, true)
                                .into_iter()
                                .map(|(bx, by, bz, s)| (dim, bx, by, bz, s)),
                        );
                    }
                    SimAction::WireSupportCheck => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let wire = world.get_block_in(dim, x, y, z);
                        if is_redstone_wire_with(wire, &regs)
                            && (y <= MIN_WORLD_Y
                                || !supports_redstone_with(
                                    world.get_block_in(dim, x, y - 1, z),
                                    &regs,
                                ))
                            && world.set_block_in(dim, x, y, z, 0)
                        {
                            updates.push((dim, x, y, z, 0));
                            self.pending_block_drops
                                .push((dim, x, y, z, regs.items.redstone));
                            self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                            updates.extend(
                                self.update_redstone_around_in(world, dim, x, y, z)
                                    .into_iter()
                                    .map(|(bx, by, bz, s)| (dim, bx, by, bz, s)),
                            );
                        }
                    }
                    SimAction::WallSupportCheck => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let state = world.get_block_in(dim, x, y, z);
                        if let Some(((dx, dy, dz), item_id)) =
                            wall_torch_support_offset_and_item_with(state, &regs)
                        {
                            let support_y = y + dy;
                            let supported = support_y >= MIN_WORLD_Y
                                && supports_redstone_with(
                                    world.get_block_in(dim, x + dx, support_y, z + dz),
                                    &regs,
                                );
                            if !supported && world.set_block_in(dim, x, y, z, 0) {
                                updates.push((dim, x, y, z, 0));
                                self.pending_block_drops.push((dim, x, y, z, item_id));
                                self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                                updates.extend(
                                    self.update_redstone_around_in(world, dim, x, y, z)
                                        .into_iter()
                                        .map(|(bx, by, bz, s)| (dim, bx, by, bz, s)),
                                );
                            }
                        }
                    }
                    SimAction::ButtonRelease => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let state = world.get_block_in(dim, x, y, z);
                        if button_is_powered_with(state, &regs) == Some(true)
                            && let Some(off_state) = button_toggle_state_with(state, &regs)
                            && world.set_block_in(dim, x, y, z, off_state)
                        {
                            updates.push((dim, x, y, z, off_state));
                            updates.extend(
                                self.update_redstone_around_in(world, dim, x, y, z)
                                    .into_iter()
                                    .map(|(bx, by, bz, s)| (dim, bx, by, bz, s)),
                            );
                        }
                    }
                    SimAction::RepeaterTick => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let state = world.get_block_in(dim, x, y, z);
                        if let Some((_delay, facing, locked, powered)) =
                            repeater_info_with(state, &regs)
                        {
                            let side_locked = redstone::repeater_side_locked_at(
                                world, dim, x, y, z, facing, &regs,
                            );
                            let (bdx, bdz) = repeater_back_dir(facing);
                            let (bx, bz) = (x + bdx, z + bdz);
                            let back = world.get_block_in(dim, bx, y, bz);
                            let back_powers = powers_neighbor_with(back, -bdx, 0, -bdz, &regs)
                                || RedstoneWireState::from_state_id_with(back, &regs)
                                    .is_some_and(|w| w.power > 0)
                                || is_block_strongly_powered_at(world, dim, bx, y, bz, &regs);
                            // Side-locked repeaters hold their output.
                            let should_power = if side_locked { powered } else { back_powers };
                            if should_power != powered || side_locked != locked {
                                let next = redstone::repeater_with_state(
                                    state,
                                    &regs,
                                    Some(should_power),
                                    Some(side_locked),
                                );
                                if next != state && world.set_block_in(dim, x, y, z, next) {
                                    updates.push((dim, x, y, z, next));
                                    let (fdx, fdz) = repeater_front_dir(facing);
                                    updates.extend(
                                        self.update_redstone_around_in(world, dim, x, y, z)
                                            .into_iter()
                                            .map(|(rx, ry, rz, s)| (dim, rx, ry, rz, s)),
                                    );
                                    updates.extend(
                                        self.update_redstone_around_in(
                                            world,
                                            dim,
                                            x + fdx,
                                            y,
                                            z + fdz,
                                        )
                                        .into_iter()
                                        .map(|(rx, ry, rz, s)| (dim, rx, ry, rz, s)),
                                    );
                                }
                            }
                        }
                    }
                    SimAction::FloorSupportCheck => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let state = world.get_block_in(dim, x, y, z);
                        if let Some(item_id) = floor_dependent_item_with(state, &regs)
                            && (y <= MIN_WORLD_Y
                                || !supports_redstone_with(
                                    world.get_block_in(dim, x, y - 1, z),
                                    &regs,
                                ))
                            && world.set_block_in(dim, x, y, z, 0)
                        {
                            updates.push((dim, x, y, z, 0));
                            self.pending_block_drops.push((dim, x, y, z, item_id));
                            self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                            updates.extend(
                                self.update_redstone_around_in(world, dim, x, y, z)
                                    .into_iter()
                                    .map(|(bx, by, bz, s)| (dim, bx, by, bz, s)),
                            );
                        }
                    }
                    SimAction::UpdateShape => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let state = world.get_block_in(dim, x, y, z);
                        if let Some(new_state) =
                            block_shapes::updated_shape_state(world, dim, x, y, z, state, &regs)
                            && world.set_block_in(dim, x, y, z, new_state)
                        {
                            updates.push((dim, x, y, z, new_state));
                            self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                        }
                    }
                    SimAction::PairUpdate => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let state = world.get_block_in(dim, x, y, z);
                        if !regs.is_air_state(state)
                            && two_block_orphaned(world, dim, x, y, z, state, &regs)
                        {
                            let air = regs.blocks.air.default_state;
                            if world.set_block_in(dim, x, y, z, air) {
                                updates.push((dim, x, y, z, air));
                                self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                            }
                        }
                    }
                    SimAction::LeafDistanceUpdate => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let state = world.get_block_in(dim, x, y, z);
                        let mut seeds = Vec::new();
                        if is_leaves_state(state, &regs) {
                            seeds.push((x, y, z));
                        } else {
                            for (dx, dy, dz) in NEIGHBOR_OFFSETS {
                                let (nx, ny, nz) = (x + dx, y + dy, z + dz);
                                if is_leaves_state(world.get_block_in(dim, nx, ny, nz), &regs) {
                                    seeds.push((nx, ny, nz));
                                }
                            }
                        }
                        let mut visited = HashSet::new();
                        for seed in seeds {
                            if visited.contains(&seed) {
                                continue;
                            }
                            self.recompute_leaf_component(
                                world,
                                dim,
                                seed,
                                &mut visited,
                                cur_tick,
                                &mut updates,
                            );
                        }
                    }
                    SimAction::LeafDecay => {
                        let regs = std::sync::Arc::clone(world.registries());
                        let state = world.get_block_in(dim, x, y, z);
                        if is_leaves_state(state, &regs) {
                            let distance = regs
                                .state_property(state, "distance")
                                .and_then(|value| value.parse::<u8>().ok());
                            let persistent =
                                regs.state_property(state, "persistent") == Some("true");
                            if let Some(distance) = distance
                                && lighting_and_growth::should_leaf_decay(distance, persistent)
                            {
                                let air = regs.blocks.air.default_state;
                                if world.set_block_in(dim, x, y, z, air) {
                                    updates.push((dim, x, y, z, air));
                                    self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                                }
                            }
                        }
                    }
                }
                if active_processed >= MAX_SCHEDULED_PER_TICK || scanned >= MAX_SCANNED_PER_TICK {
                    break;
                }
            }
            if !bucket.is_empty() {
                self.queue.insert(first_tick, bucket);
            }
            if overloaded {
                break;
            }
        }
        updates
    }

    /// Takes item drops produced when support-dependent blocks break.
    pub fn take_support_drops(&mut self) -> Vec<(DimensionId, i32, i32, i32, i32)> {
        std::mem::take(&mut self.pending_block_drops)
    }

    /// Whether any hopper is currently registered for transfer ticking.
    #[must_use]
    pub fn has_hoppers(&self) -> bool {
        !self.hopper_states.is_empty()
    }

    /// Advances every registered hopper (seen via `on_block_changed_in`) by
    /// one tick against the chest-container store: moves one item from the
    /// chest above into the chest below, honouring the 8-tick hopper
    /// cooldown and redstone locking (strongly powered hoppers skip).
    /// Returns the number of transfers.
    ///
    /// Called from the net tick loop (world -> sim -> containers lock
    /// order). Item components are not carried (the chest store tracks
    /// them separately); merges match on item id + free count only.
    pub fn tick_hoppers(
        &mut self,
        world: &mut WorldState,
        containers: &mut crate::world::containers::ContainerStore,
    ) -> usize {
        let regs = std::sync::Arc::clone(world.registries());
        let mut transfers = 0usize;
        let positions: Vec<(DimensionId, i32, i32, i32)> =
            self.hopper_states.keys().copied().collect();
        for (dim, x, y, z) in positions {
            if !regs
                .block_by_state(world.get_block_in(dim, x, y, z))
                .is_some_and(|b| b.name == "minecraft:hopper")
            {
                self.hopper_states.remove(&(dim, x, y, z));
                continue;
            }
            if is_block_strongly_powered_at(world, dim, x, y, z, &regs) {
                continue;
            }
            let Some(item_id) = containers
                .get_chest_mut_in(dim, x, y + 1, z)
                .and_then(|slots| slots.iter().find(|s| s.count > 0).map(|s| s.item_id))
            else {
                continue;
            };
            let dest_has_room =
                containers
                    .get_chest_mut_in(dim, x, y - 1, z)
                    .is_some_and(|slots| {
                        slots
                            .iter()
                            .any(|s| s.count <= 0 || (s.item_id == item_id && s.count < 64))
                    });
            if !dest_has_room {
                continue;
            }
            let Some(state) = self.hopper_states.get_mut(&(dim, x, y, z)) else {
                continue;
            };
            if !state.tick_transfer() {
                continue;
            }
            if let Some(slots) = containers.get_chest_mut_in(dim, x, y + 1, z) {
                for slot in slots.iter_mut() {
                    if slot.count > 0 {
                        slot.count -= 1;
                        break;
                    }
                }
            }
            if let Some(slots) = containers.get_chest_mut_in(dim, x, y - 1, z) {
                let placed = slots
                    .iter_mut()
                    .find(|s| s.item_id == item_id && s.count > 0 && s.count < 64);
                match placed {
                    Some(slot) => slot.count += 1,
                    None => {
                        if let Some(slot) = slots.iter_mut().find(|s| s.count <= 0) {
                            slot.item_id = item_id;
                            slot.count = 1;
                        }
                    }
                }
            }
            containers.mark_dirty();
            transfers += 1;
        }
        transfers
    }

    /// Advances all active falling-block entities by one tick, handling gravity, water hardening, and landing.
    #[allow(clippy::type_complexity)]
    pub fn tick_falling_blocks(
        &mut self,
        world: &mut WorldState,
        cur_tick: u64,
    ) -> (Vec<(DimensionId, i32, i32, i32, u16)>, Vec<i32>) {
        let mut block_updates = Vec::new();
        let mut removed_ids = Vec::new();
        let mut remaining = Vec::with_capacity(self.falling_blocks.len());

        let entities = std::mem::take(&mut self.falling_blocks);
        for mut fb in entities {
            fb.age_ticks = fb.age_ticks.saturating_add(1);
            fb.vy -= 0.04;
            fb.vy *= 0.98;
            fb.y += fb.vy;

            let bx = fb.x.floor() as i32;
            let by = fb.y.floor() as i32;
            let bz = fb.z.floor() as i32;

            if by < MIN_WORLD_Y || fb.age_ticks > 600 {
                removed_ids.push(fb.entity_id);
                continue;
            }

            let regs = std::sync::Arc::clone(world.registries());
            let at_pos = world.get_block_in(fb.dim, bx, by, bz);
            let hardened = regs.block_by_state(fb.block_state).and_then(|block| {
                let in_water = regs
                    .block_by_state(at_pos)
                    .is_some_and(|b| b.name == "minecraft:water");
                in_water
                    .then(|| block.name.strip_suffix("_concrete_powder"))
                    .flatten()
                    .and_then(|color| regs.block_by_name(&format!("{color}_concrete")))
                    .map(|b| b.default_state)
            });
            if let Some(concrete_state) = hardened {
                if world.set_block_in(fb.dim, bx, by, bz, concrete_state) {
                    block_updates.push((fb.dim, bx, by, bz, concrete_state));
                    self.on_block_changed_in(world, fb.dim, bx, by, bz, cur_tick);
                }
                removed_ids.push(fb.entity_id);
                continue;
            }

            if !is_fall_through(at_pos, &regs) {
                let supports_top = rad_version::shapes::block_supports_top_face_with(
                    at_pos,
                    regs.provider().as_ref(),
                )
                .unwrap_or(true);
                if !supports_top {
                    let empty_collision = rad_version::shapes::block_collision_shape_with(
                        at_pos,
                        regs.provider().as_ref(),
                    )
                    .is_some_and(|s| s.as_boxes().is_empty());
                    let drop_y = if empty_collision { by } else { by + 1 };
                    if let Some(item_id) = regs
                        .block_by_state(fb.block_state)
                        .and_then(|b| regs.item_by_name(&b.name))
                    {
                        self.pending_block_drops
                            .push((fb.dim, bx, drop_y, bz, item_id));
                    }
                    self.dirty = true;
                    self.revision = self.revision.wrapping_add(1);
                    removed_ids.push(fb.entity_id);
                    continue;
                }
                let land_y = by + 1;
                let land_cur = world.get_block_in(fb.dim, bx, land_y, bz);
                if is_fall_through(land_cur, &regs)
                    && world.set_block_in(fb.dim, bx, land_y, bz, fb.block_state)
                {
                    block_updates.push((fb.dim, bx, land_y, bz, fb.block_state));
                    self.on_block_changed_in(world, fb.dim, bx, land_y, bz, cur_tick);
                }
                self.dirty = true;
                self.revision = self.revision.wrapping_add(1);
                removed_ids.push(fb.entity_id);
                continue;
            }

            remaining.push(fb);
        }

        self.falling_blocks = remaining;
        (block_updates, removed_ids)
    }

    /// One fire tick: extinguish when unsupported (both profiles); in the
    /// vanilla profile (`fire_spread_enabled`) also age via the shared
    /// `step_fire` helper, burn out at max age, and ignite one deterministic
    /// flammable neighbour on spread. `doFireTick`/rain are not plumbed into
    /// the sim scheduler yet, so the helper is called with them enabled/dry
    /// (tracked gap).
    #[allow(clippy::too_many_arguments)]
    fn step_fire_tick(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        cur_tick: u64,
        updates: &mut Vec<(DimensionId, i32, i32, i32, u16)>,
    ) {
        let regs = std::sync::Arc::clone(world.registries());
        let air = regs.blocks.air.default_state;
        let cur = world.get_block_in(dim, x, y, z);
        let is_fire = regs
            .block_by_state(cur)
            .is_some_and(|b| b.name == "minecraft:fire");
        if !is_fire {
            return;
        }
        let unsupported =
            y <= MIN_WORLD_Y || regs.is_air_state(world.get_block_in(dim, x, y - 1, z));
        if unsupported {
            if world.set_block_in(dim, x, y, z, air) {
                updates.push((dim, x, y, z, air));
            }
            return;
        }
        if !self.rules.fire_spread_enabled {
            return;
        }
        let age: u8 = regs
            .state_property(cur, "age")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let flammable_at = |world: &mut WorldState, nx: i32, ny: i32, nz: i32| {
            regs.block_by_state(world.get_block_in(dim, nx, ny, nz))
                .is_some_and(|b| fluids_fire_gravity::is_flammable_block_name(&b.name))
        };
        let has_flammable = NEIGHBOR_OFFSETS
            .iter()
            .any(|&(dx, dy, dz)| flammable_at(world, x + dx, y + dy, z + dz));
        match fluids_fire_gravity::step_fire(age, true, has_flammable, false) {
            fluids_fire_gravity::FireOutcome::BurnOut => {
                if world.set_block_in(dim, x, y, z, air) {
                    updates.push((dim, x, y, z, air));
                    self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                }
            }
            outcome => {
                let (new_age, spread) = match outcome {
                    fluids_fire_gravity::FireOutcome::Keep(new_age) => (new_age, false),
                    fluids_fire_gravity::FireOutcome::Spread(new_age) => (new_age, true),
                    fluids_fire_gravity::FireOutcome::BurnOut => unreachable!(),
                };
                if let Some(next) =
                    regs.state_with_properties(cur, &[("age", &new_age.to_string())])
                    && next != cur
                    && world.set_block_in(dim, x, y, z, next)
                {
                    updates.push((dim, x, y, z, next));
                }
                self.push(ScheduledEntry {
                    due_tick: cur_tick.saturating_add(1),
                    dim,
                    x,
                    y,
                    z,
                    action: SimAction::FireExtinguish,
                });
                if spread {
                    for (dx, dy, dz) in NEIGHBOR_OFFSETS {
                        let (nx, ny, nz) = (x + dx, y + dy, z + dz);
                        if flammable_at(world, nx, ny, nz) {
                            let fire = regs.blocks.fire.default_state;
                            if world.set_block_in(dim, nx, ny, nz, fire) {
                                updates.push((dim, nx, ny, nz, fire));
                                self.on_block_changed_in(world, dim, nx, ny, nz, cur_tick);
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_fluid_spread(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        x: i32,
        y: i32,
        z: i32,
        cur_tick: u64,
        updates: &mut Vec<(DimensionId, i32, i32, i32, u16)>,
    ) {
        let regs = std::sync::Arc::clone(world.registries());
        let cur = world.get_block_in(dim, x, y, z);
        let Some((fluid, level)) = classify_fluid(cur, &regs) else {
            return;
        };

        let delay = fluid.tick_delay(dim, &self.rules);
        let step = fluid.level_step(dim);
        let max_level = fluid.max_flow_level(dim);
        let horiz = [(x + 1, z), (x - 1, z), (x, z + 1), (x, z - 1)];

        // Check infinite water source & flowing fluid decay.
        if level > 0 {
            let above_same = classify_fluid(world.get_block_in(dim, x, y + 1, z), &regs)
                .is_some_and(|(k, _)| k == fluid);
            let mut min_neighbor: Option<u8> = None;
            let mut water_sources = 0u8;
            for (nx, nz) in horiz {
                if let Some((nk, nl)) = classify_fluid(world.get_block_in(dim, nx, y, nz), &regs)
                    && nk == fluid
                {
                    if fluid == FluidKind::Water && nl == 0 {
                        water_sources = water_sources.saturating_add(1);
                    }
                    let eff = if nl >= 8 { 0 } else { nl };
                    min_neighbor = Some(min_neighbor.map_or(eff, |m| m.min(eff)));
                }
            }

            if fluid == FluidKind::Water {
                let below = world.get_block_in(dim, x, y - 1, z);
                let below_supports_source = !regs.is_air_state(below)
                    && classify_fluid(below, &regs)
                        .is_none_or(|(k, l)| k == FluidKind::Water && l == 0);
                if self.rules.infinite_water_enabled
                    && fluids_fire_gravity::forms_infinite_water_source(
                        water_sources,
                        below_supports_source,
                    )
                    && let Some(src) = fluid.state_for_level(0, &regs)
                    && world.set_block_in(dim, x, y, z, src)
                {
                    updates.push((dim, x, y, z, src));
                    self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                    return;
                }
            }

            let target_level = if above_same {
                Some(8)
            } else {
                min_neighbor
                    .map(|m| m.saturating_add(step))
                    .filter(|&nl| nl <= max_level)
            };

            match target_level {
                None => {
                    let air = regs.blocks.air.default_state;
                    if world.set_block_in(dim, x, y, z, air) {
                        updates.push((dim, x, y, z, air));
                        self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                    }
                    return;
                }
                Some(nl) if nl != level => {
                    if let Some(new_state) = fluid.state_for_level(nl, &regs)
                        && world.set_block_in(dim, x, y, z, new_state)
                    {
                        updates.push((dim, x, y, z, new_state));
                        self.push(ScheduledEntry {
                            due_tick: cur_tick.saturating_add(delay),
                            dim,
                            x,
                            y,
                            z,
                            action: SimAction::FluidSpread { depth: nl },
                        });
                    }
                    return;
                }
                _ => {}
            }
        }

        // Flow downward.
        if y > MIN_WORLD_Y {
            let below = world.get_block_in(dim, x, y - 1, z);
            if self.rules.fluid_interactions_full && fluid == FluidKind::Lava {
                let name_at = |state: u16| regs.block_by_state(state).map(|b| b.name.clone());
                // Basalt: lava flowing over soul soil next to blue ice.
                if name_at(below).as_deref() == Some("minecraft:soul_soil") {
                    let near_blue_ice = horiz.iter().any(|&(nx, nz)| {
                        [y, y - 1].iter().any(|&ny| {
                            name_at(world.get_block_in(dim, nx, ny, nz)).as_deref()
                                == Some("minecraft:blue_ice")
                        })
                    });
                    if fluids_fire_gravity::resolve_fluid_interaction(
                        level == 0,
                        false,
                        false,
                        near_blue_ice,
                    ) == fluids_fire_gravity::FluidInteraction::Basalt
                        && let Some(basalt) = regs.block_by_name("minecraft:basalt")
                        && world.set_block_in(dim, x, y, z, basalt.default_state)
                    {
                        updates.push((dim, x, y, z, basalt.default_state));
                        self.on_block_changed_in(world, dim, x, y, z, cur_tick);
                        return;
                    }
                }
                // Lava flowing/falling into water below (stone when falling).
                if let Some((FluidKind::Water, _)) = classify_fluid(below, &regs) {
                    let interaction = fluids_fire_gravity::resolve_fluid_interaction(
                        level == 0,
                        level >= 8,
                        true,
                        false,
                    );
                    if let Some(block) = fluid_interaction_block_name(interaction)
                        .and_then(|name| regs.block_by_name(name))
                        && world.set_block_in(dim, x, y - 1, z, block.default_state)
                    {
                        updates.push((dim, x, y - 1, z, block.default_state));
                        self.on_block_changed_in(world, dim, x, y - 1, z, cur_tick);
                    }
                    return;
                }
            }
            if fluid == FluidKind::Water
                && let Some((FluidKind::Lava, lava_lvl)) = classify_fluid(below, &regs)
            {
                let hardened = if lava_lvl == 0 {
                    regs.block_by_name("minecraft:obsidian")
                } else {
                    regs.block_by_name("minecraft:cobblestone")
                };
                if let Some(b) = hardened
                    && world.set_block_in(dim, x, y - 1, z, b.default_state)
                {
                    updates.push((dim, x, y - 1, z, b.default_state));
                    self.on_block_changed_in(world, dim, x, y - 1, z, cur_tick);
                }
                return;
            }
            if regs.is_air_state(below)
                && let Some(fall_state) = fluid.state_for_level(8, &regs)
                && world.set_block_in(dim, x, y - 1, z, fall_state)
            {
                updates.push((dim, x, y - 1, z, fall_state));
                self.push(ScheduledEntry {
                    due_tick: cur_tick.saturating_add(delay),
                    dim,
                    x,
                    y: y - 1,
                    z,
                    action: SimAction::FluidSpread { depth: 8 },
                });
                if level != 0 {
                    return;
                }
            } else if classify_fluid(below, &regs).is_some_and(|(k, _)| k == fluid) && level != 0 {
                return;
            }
        }

        // Flow horizontally.
        let eff_level = if level >= 8 { 0 } else { level };
        let next_level = eff_level.saturating_add(step);
        if next_level <= max_level
            && let Some(flow_state) = fluid.state_for_level(next_level, &regs)
        {
            for (nx, nz) in horiz {
                let target = world.get_block_in(dim, nx, y, nz);
                if fluid == FluidKind::Water
                    && let Some((FluidKind::Lava, lava_lvl)) = classify_fluid(target, &regs)
                {
                    let interaction = fluids_fire_gravity::resolve_fluid_interaction(
                        lava_lvl == 0,
                        false,
                        true,
                        false,
                    );
                    let hardened = fluid_interaction_block_name(interaction)
                        .and_then(|name| regs.block_by_name(name));
                    if let Some(b) = hardened
                        && world.set_block_in(dim, nx, y, nz, b.default_state)
                    {
                        updates.push((dim, nx, y, nz, b.default_state));
                        self.on_block_changed_in(world, dim, nx, y, nz, cur_tick);
                    }
                    continue;
                }
                if fluid == FluidKind::Lava
                    && let Some((FluidKind::Water, _)) = classify_fluid(target, &regs)
                {
                    // Vanilla: source lava meeting water forms obsidian;
                    // balanced keeps the historical always-cobblestone subset.
                    let hardened_name = if self.rules.fluid_interactions_full {
                        fluid_interaction_block_name(
                            fluids_fire_gravity::resolve_fluid_interaction(
                                level == 0,
                                false,
                                true,
                                false,
                            ),
                        )
                    } else {
                        Some("minecraft:cobblestone")
                    };
                    if let Some(block) = hardened_name.and_then(|name| regs.block_by_name(name))
                        && world.set_block_in(dim, nx, y, nz, block.default_state)
                    {
                        updates.push((dim, nx, y, nz, block.default_state));
                        self.on_block_changed_in(world, dim, nx, y, nz, cur_tick);
                    }
                    continue;
                }
                if regs.is_air_state(target) && world.set_block_in(dim, nx, y, nz, flow_state) {
                    updates.push((dim, nx, y, nz, flow_state));
                    self.push(ScheduledEntry {
                        due_tick: cur_tick.saturating_add(delay),
                        dim,
                        x: nx,
                        y,
                        z: nz,
                        action: SimAction::FluidSpread { depth: next_level },
                    });
                }
            }
        }
    }

    /// Recomputes `distance` for the leaves connected to `seed` and schedules decay.
    ///
    /// The whole connected leaf component is walked (through leaves only), the
    /// adjacent log/wood blocks are collected as distance-0 sources, and every
    /// leaf is assigned its shortest distance capped at 7. Non-persistent leaves
    /// that end at distance 7 schedule a [`SimAction::LeafDecay`].
    fn recompute_leaf_component(
        &mut self,
        world: &mut WorldState,
        dim: DimensionId,
        seed: (i32, i32, i32),
        visited: &mut HashSet<(i32, i32, i32)>,
        cur_tick: u64,
        updates: &mut Vec<(DimensionId, i32, i32, i32, u16)>,
    ) {
        let regs = std::sync::Arc::clone(world.registries());
        let mut component: Vec<(i32, i32, i32)> = Vec::new();
        let mut in_component: HashSet<(i32, i32, i32)> = HashSet::new();
        let mut logs: Vec<(i32, i32, i32)> = Vec::new();
        let mut log_set: HashSet<(i32, i32, i32)> = HashSet::new();
        let mut queue: VecDeque<(i32, i32, i32)> = VecDeque::from([seed]);
        while let Some(pos) = queue.pop_front() {
            if in_component.contains(&pos) || component.len() >= MAX_LEAF_COMPONENT {
                continue;
            }
            if !is_leaves_state(world.get_block_in(dim, pos.0, pos.1, pos.2), &regs) {
                continue;
            }
            in_component.insert(pos);
            component.push(pos);
            for (dx, dy, dz) in NEIGHBOR_OFFSETS {
                let neighbor = (pos.0 + dx, pos.1 + dy, pos.2 + dz);
                let neighbor_state = world.get_block_in(dim, neighbor.0, neighbor.1, neighbor.2);
                if is_leaves_state(neighbor_state, &regs) {
                    if !in_component.contains(&neighbor) {
                        queue.push_back(neighbor);
                    }
                } else if is_log_or_wood_state(neighbor_state, &regs) && log_set.insert(neighbor) {
                    logs.push(neighbor);
                }
            }
        }
        visited.extend(component.iter().copied());
        let distances = lighting_and_growth::leaf_distances_from_logs(&logs, |x, y, z| {
            in_component.contains(&(x, y, z))
        });
        for pos in component {
            let current = world.get_block_in(dim, pos.0, pos.1, pos.2);
            let distance = distances.get(&pos).copied().unwrap_or(7).max(1);
            let value = distance.to_string();
            let state = regs
                .state_with_properties(current, &[("distance", value.as_str())])
                .unwrap_or(current);
            if state != current && !world.set_block_in(dim, pos.0, pos.1, pos.2, state) {
                continue;
            }
            if state != current {
                updates.push((dim, pos.0, pos.1, pos.2, state));
            }
            let persistent = regs.state_property(state, "persistent") == Some("true");
            if regs.state_property(state, "distance").is_some()
                && lighting_and_growth::should_leaf_decay(distance, persistent)
            {
                self.push(ScheduledEntry {
                    due_tick: cur_tick.saturating_add(1),
                    dim,
                    x: pos.0,
                    y: pos.1,
                    z: pos.2,
                    action: SimAction::LeafDecay,
                });
            }
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod ported_sim_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bed_yaw_mapping_and_companion_positions() {
        assert_eq!(horizontal_facing_from_yaw(0.0), "south");
        assert_eq!(horizontal_facing_from_yaw(90.0), "west");
        assert_eq!(horizontal_facing_from_yaw(180.0), "north");
        assert_eq!(horizontal_facing_from_yaw(270.0), "east");
        assert_eq!(horizontal_facing_from_yaw(-90.0), "east");
        assert_eq!(horizontal_facing_from_yaw(360.0), "south");

        let pos = (2, 64, 2);
        assert_eq!(bed_companion_pos(pos, "foot", "south"), (2, 64, 3));
        assert_eq!(bed_companion_pos(pos, "head", "south"), (2, 64, 1));
        assert_eq!(bed_companion_pos(pos, "foot", "west"), (1, 64, 2));
        assert_eq!(bed_companion_pos(pos, "head", "east"), (1, 64, 2));
    }

    #[test]
    fn tall_plant_companion_is_the_other_half() {
        assert_eq!(tall_plant_companion_y(64, "lower"), 65);
        assert_eq!(tall_plant_companion_y(64, "upper"), 63);
        assert_eq!(tall_plant_companion_y(64, "unknown"), 65);
    }

    #[test]
    fn tag_contains_resolves_nested_members() {
        let tags = vec![
            TagDefinition {
                name: "minecraft:dirt".to_owned(),
                members: vec![
                    "minecraft:dirt".to_owned(),
                    "minecraft:coarse_dirt".to_owned(),
                ],
            },
            TagDefinition {
                name: "minecraft:supports_vegetation".to_owned(),
                members: vec![
                    "#minecraft:dirt".to_owned(),
                    "minecraft:farmland".to_owned(),
                ],
            },
        ];
        assert_eq!(
            tag_contains(
                &tags,
                "minecraft:supports_vegetation",
                "minecraft:coarse_dirt"
            ),
            Some(true)
        );
        assert_eq!(
            tag_contains(&tags, "minecraft:supports_vegetation", "minecraft:farmland"),
            Some(true)
        );
        assert_eq!(
            tag_contains(&tags, "minecraft:supports_vegetation", "minecraft:stone"),
            Some(false)
        );
        assert_eq!(
            tag_contains(&tags, "minecraft:missing", "minecraft:dirt"),
            None
        );
    }

    fn synthetic_world() -> (WorldState, std::sync::Arc<Version26_3Registries>) {
        let regs = std::sync::Arc::new(
            Version26_3Registries::from_provider(
                std::sync::Arc::new(crate::registries::synthetic_26_3_test_provider()),
                true,
            )
            .expect("synthetic registries"),
        );
        (
            WorldState::new_with_registries(None, std::sync::Arc::clone(&regs)),
            regs,
        )
    }

    fn synthetic_block(regs: &Version26_3Registries, name: &str) -> u16 {
        regs.block_by_name(name)
            .unwrap_or_else(|| panic!("missing synthetic block {name}"))
            .default_state
    }

    #[test]
    fn gravity_sand_falls_and_lands_on_bedrock() {
        let (mut world, regs) = synthetic_world();
        let mut sim = WorldSim::default();
        let dim = DimensionId::Overworld;
        let bedrock = synthetic_block(&regs, "minecraft:bedrock");
        let sand = synthetic_block(&regs, "minecraft:sand");
        assert!(world.set_block_in(dim, 2, 63, 2, bedrock));
        assert!(world.set_block_in(dim, 2, 66, 2, sand));
        sim.on_block_changed_in(&mut world, dim, 2, 66, 2, 0);
        for tick in 1..=20u64 {
            sim.step(&mut world, tick);
            sim.tick_falling_blocks(&mut world, tick);
        }
        assert_eq!(
            world.get_block_in(dim, 2, 64, 2),
            sand,
            "sand lands at y=64"
        );
        assert_eq!(world.get_block_in(dim, 2, 65, 2), 0);
        assert_eq!(world.get_block_in(dim, 2, 66, 2), 0);
        assert!(sim.falling_blocks.is_empty());
    }

    #[test]
    fn fluid_spread_one_step_down_then_sideways() {
        let (mut world, regs) = synthetic_world();
        let mut sim = WorldSim::default();
        let dim = DimensionId::Overworld;
        let bedrock = synthetic_block(&regs, "minecraft:bedrock");
        let water = regs.block_by_name("minecraft:water").unwrap();
        for x in 3..=8 {
            assert!(world.set_block_in(dim, x, 63, 5, bedrock));
        }
        assert!(world.set_block_in(dim, 5, 65, 5, water.min_state)); // source
        sim.on_block_changed_in(&mut world, dim, 5, 65, 5, 0);
        // Water delay is 5 ticks: falls to y=64 as a falling column (level 8).
        for tick in 1..=5u64 {
            sim.step(&mut world, tick);
        }
        assert_eq!(
            world.get_block_in(dim, 5, 64, 5),
            water.min_state + 8,
            "falling water level 8 below the source"
        );
        // Level-1 spread to the east neighbour after another delay period.
        for tick in 6..=10u64 {
            sim.step(&mut world, tick);
        }
        assert_eq!(
            world.get_block_in(dim, 6, 64, 5),
            water.min_state + 1,
            "one horizontal spread step is level 1"
        );
        assert_eq!(world.get_block_in(dim, 8, 64, 5), 0, "spread stays bounded");
    }

    #[test]
    fn fire_supported_persists_in_vanilla_but_unsupported_extinguishes() {
        use crate::config::{SimulationProfile, SimulationRules};
        let fire = |regs: &Version26_3Registries| synthetic_block(regs, "minecraft:fire");
        let planks = |regs: &Version26_3Registries| synthetic_block(regs, "minecraft:oak_planks");

        // Vanilla profile, supported fire on planks: not extinguished.
        let (mut world, regs) = synthetic_world();
        let mut sim = WorldSim::default();
        sim.set_rules(SimulationRules::for_profile(SimulationProfile::Vanilla));
        let dim = DimensionId::Overworld;
        assert!(world.set_block_in(dim, 0, 64, 0, planks(&regs)));
        assert!(world.set_block_in(dim, 0, 65, 0, fire(&regs)));
        sim.on_block_changed_in(&mut world, dim, 0, 65, 0, 0);
        for tick in 1..=6u64 {
            sim.step(&mut world, tick);
        }
        assert_eq!(
            world.get_block_in(dim, 0, 65, 0),
            fire(&regs),
            "supported fire survives in vanilla profile"
        );

        // Balanced default: unsupported fire (air below) still extinguishes.
        let (mut world, regs) = synthetic_world();
        let mut sim = WorldSim::default();
        assert!(world.set_block_in(dim, 0, 65, 0, fire(&regs)));
        sim.on_block_changed_in(&mut world, dim, 0, 65, 0, 0);
        for tick in 1..=6u64 {
            sim.step(&mut world, tick);
        }
        assert_eq!(world.get_block_in(dim, 0, 65, 0), 0);
    }

    #[test]
    fn overload_cap_and_rule_consistency() {
        // cap 0 (vanilla) never defers; a huge cap does not defer instantly.
        assert!(!sim_overload_exceeded(std::time::Instant::now(), 0));
        assert!(!sim_overload_exceeded(std::time::Instant::now(), u32::MAX));
        assert_eq!(
            SimulationRules::default().piston_push_limit,
            mechanics::PISTON_PUSH_LIMIT
        );
        assert_eq!(
            SimulationRules::for_profile(crate::config::SimulationProfile::Vanilla)
                .piston_push_limit,
            mechanics::PISTON_PUSH_LIMIT
        );
        // Fluid delays consumed from rules match the historical defaults.
        let rules = SimulationRules::default();
        assert_eq!(
            FluidKind::Water.tick_delay(DimensionId::Overworld, &rules),
            5
        );
        assert_eq!(
            FluidKind::Lava.tick_delay(DimensionId::Overworld, &rules),
            30
        );
        assert_eq!(FluidKind::Lava.tick_delay(DimensionId::Nether, &rules), 10);
        // New scheduled actions roundtrip through sim_queue persistence tags.
        for action in [
            SimAction::ObserverTick,
            SimAction::ComparatorTick,
            SimAction::TorchTick,
        ] {
            assert_eq!(SimAction::decode_tag(&action.encode_tag()), Some(action));
        }
    }

    #[test]
    fn vanilla_block_ticks_map_or_quarantine_with_counts() {
        use rad_core::nbt::NbtTag;

        fn tick(name: &str, x: i32, y: i32, z: i32, t: i32) -> BTreeMap<String, NbtTag> {
            let mut map = BTreeMap::new();
            map.insert("i".to_owned(), NbtTag::String(name.to_owned()));
            map.insert("x".to_owned(), NbtTag::Int(x));
            map.insert("y".to_owned(), NbtTag::Int(y));
            map.insert("z".to_owned(), NbtTag::Int(z));
            map.insert("t".to_owned(), NbtTag::Int(t));
            map
        }

        let mut sim = WorldSim::default();
        // Vanilla tick types with a live simulation action.
        for (name, x) in [
            ("minecraft:water", 1),
            ("minecraft:lava", 2),
            ("minecraft:sand", 3),
            ("minecraft:white_concrete_powder", 4),
            ("minecraft:repeater", 5),
            ("minecraft:observer", 6),
            ("minecraft:redstone_torch", 7),
            ("minecraft:oak_button", 8),
            ("minecraft:redstone_wire", 9),
            ("minecraft:wheat", 10),
        ] {
            assert_eq!(
                sim.schedule_loaded_vanilla_tick(DimensionId::Overworld, &tick(name, x, 64, 0, 3)),
                LoadedTickOutcome::Scheduled,
                "{name} must map onto a simulation action"
            );
        }
        // Unsupported types are quarantined with their names, never run.
        for (name, x) in [("minecraft:hopper", 11), ("minecraft:piston", 12)] {
            assert_eq!(
                sim.schedule_loaded_vanilla_tick(DimensionId::Overworld, &tick(name, x, 64, 0, 1)),
                LoadedTickOutcome::Quarantined
            );
        }
        // A RadByte action tag wins over the Vanilla name mapping.
        let mut tagged = tick("minecraft:hopper", 13, 64, 0, 1);
        tagged.insert(
            "rad_action".to_owned(),
            NbtTag::String("observer_tick".to_owned()),
        );
        assert_eq!(
            sim.schedule_loaded_vanilla_tick(DimensionId::Overworld, &tagged),
            LoadedTickOutcome::Scheduled
        );
        // Missing coordinates are malformed, not silently skipped.
        let mut bad = BTreeMap::new();
        bad.insert("i".to_owned(), NbtTag::String("minecraft:water".to_owned()));
        assert_eq!(
            sim.schedule_loaded_vanilla_tick(DimensionId::Overworld, &bad),
            LoadedTickOutcome::Malformed
        );

        let stats = sim.loaded_tick_import_stats().clone();
        assert_eq!(stats.scheduled, 11);
        assert_eq!(stats.quarantined, 2);
        assert_eq!(stats.malformed, 1);
        assert_eq!(stats.queue_full, 0);
        assert!(stats.quarantined_names.contains("minecraft:hopper"));
        assert!(stats.quarantined_names.contains("minecraft:piston"));
        assert_eq!(sim.pending_count(), 11);

        sim.clear_loaded_tick_import_stats();
        assert_eq!(
            sim.loaded_tick_import_stats(),
            &LoadedTickImportStats::default()
        );
    }
}
