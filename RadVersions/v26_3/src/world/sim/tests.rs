//! Ported orphaned `world::sim` tests (Wave 22, P2 #11).
//!
//! These tests predate the registry/provider rewrite: they used a removed
//! `mc_blocks::*` table, hardcoded vanilla state IDs, and
//! `WorldState::new(..)`. They are ported here against the live APIs:
//! block/item lookups go through `Version26_3Registries` built from the
//! extended test provider below (modelled on the `RedstoneTestProvider`
//! fixture in `redstone.rs`, widened with the blocks/items these tests
//! exercise), and worlds are built with `WorldState::new_with_registries`.
//!
//! State-construction conventions follow the live helpers in `redstone.rs`:
//! their property-driven path is used where a property schema exists
//! (redstone wire here); every other block relies on the legacy offset
//! layout the helpers fall back to when no schema is present (powered
//! digit `0` = true, `1` = false; lamp `min_state` = on,
//! `default_state` = off; piston extended states first, then facing).

use super::*;
use crate::registries::synthetic_26_3_test_provider;
use rad_core::registry_provider::{
    BlockRegistryEntry, RegistryProvider, RegistryProviderError, RegistryTagSet, TagDefinition,
    VersionMetadata,
};
use rad_core::version_package::BlockPropertyDef;
use std::sync::Arc;

/// One block's property schema in the test provider (wire only; see module docs).
#[derive(Debug)]
struct PortBlockProperties {
    name: String,
    min_state: u16,
    properties: Vec<BlockPropertyDef>,
}

fn port_property(name: &str, values: &[&str]) -> BlockPropertyDef {
    BlockPropertyDef {
        name: name.to_owned(),
        values: values.iter().map(|value| (*value).to_owned()).collect(),
    }
}

/// Registry provider for the ported tests: the synthetic base blocks (with
/// the state counts the live helpers expect) plus the extra blocks/items
/// the orphaned tests need. Item IDs for the base items are the synthetic
/// provider's; extra items are allocated from 1000 upward.
#[derive(Debug)]
struct PortTestProvider {
    base: crate::registries::Synthetic26_3TestProvider,
    blocks: Vec<BlockRegistryEntry>,
    properties: Vec<PortBlockProperties>,
    extra_items: Vec<(String, i32)>,
}

impl PortTestProvider {
    fn new() -> Self {
        let base = synthetic_26_3_test_provider();
        let mut blocks: Vec<BlockRegistryEntry> = Vec::new();
        let mut next_state = 0u16;
        let mut idx = 0u16;
        while let Some(entry) = base.block_by_state(idx) {
            // State-count overrides the live helpers assume: wire needs the
            // full 1296-state property space, wheat ages 0..=7, furnace has
            // facing x lit, lever has face x facing x powered.
            let count = match entry.name.as_str() {
                "minecraft:redstone_wire" => 1296,
                "minecraft:wheat" => 8,
                "minecraft:furnace" => 8,
                "minecraft:lever" => 24,
                _ => entry.max_state - entry.min_state + 1,
            };
            let min_state = next_state;
            let max_state = min_state + count - 1;
            // Lamp convention in `update_redstone_around_in`: `min_state`
            // reads as on and `default_state` as off, so seed off at +1.
            let default_state = if entry.name == "minecraft:redstone_lamp" {
                min_state + 1
            } else {
                min_state
            };
            blocks.push(BlockRegistryEntry {
                block_id: blocks.len() as u16,
                name: entry.name.clone(),
                default_state,
                min_state,
                max_state,
            });
            next_state = max_state + 1;
            idx = entry.max_state + 1;
        }
        // Extra blocks with the legacy-layout state counts the helpers use:
        // piston/sticky 12 (facing x extended), head 24, repeater 64,
        // button 24, door 64, trapdoor/fence gate enough for the `open`
        // bit toggles, wall torch 4 (one per horizontal facing).
        for (name, count) in [
            ("minecraft:stone", 1u16),
            ("minecraft:cobblestone", 1),
            ("minecraft:redstone_block", 1),
            ("minecraft:torch", 1),
            ("minecraft:rail", 16),
            ("minecraft:stone_pressure_plate", 16),
            ("minecraft:red_sand", 1),
            ("minecraft:white_concrete_powder", 1),
            ("minecraft:white_concrete", 1),
            ("minecraft:wall_torch", 4),
            ("minecraft:stone_button", 24),
            ("minecraft:oak_door", 64),
            ("minecraft:oak_trapdoor", 128),
            ("minecraft:oak_fence_gate", 64),
            ("minecraft:piston", 12),
            ("minecraft:sticky_piston", 12),
            ("minecraft:piston_head", 24),
            ("minecraft:repeater", 64),
        ] {
            let min_state = next_state;
            let max_state = min_state + count - 1;
            blocks.push(BlockRegistryEntry {
                block_id: blocks.len() as u16,
                name: name.to_owned(),
                default_state: min_state,
                min_state,
                max_state,
            });
            next_state = max_state + 1;
        }
        let properties = [(
            "minecraft:redstone_wire",
            vec![
                port_property("north", &["none", "side", "up"]),
                port_property("east", &["none", "side", "up"]),
                port_property("south", &["none", "side", "up"]),
                port_property("west", &["none", "side", "up"]),
                port_property(
                    "power",
                    &[
                        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13",
                        "14", "15",
                    ],
                ),
            ],
        )]
        .into_iter()
        .filter_map(|(name, properties)| {
            blocks
                .iter()
                .find(|block| block.name == name)
                .map(|block| PortBlockProperties {
                    name: name.to_owned(),
                    min_state: block.min_state,
                    properties,
                })
        })
        .collect();
        let extra_item_names = [
            "minecraft:stone",
            "minecraft:sand",
            "minecraft:red_sand",
            "minecraft:gravel",
            "minecraft:rail",
            "minecraft:stone_pressure_plate",
            "minecraft:white_concrete",
            "minecraft:white_concrete_powder",
            "minecraft:stone_button",
        ];
        let extra_items = extra_item_names
            .into_iter()
            .enumerate()
            .map(|(index, name)| (name.to_owned(), 1000 + index as i32))
            .collect();
        Self {
            base,
            blocks,
            properties,
            extra_items,
        }
    }
}

fn port_property_stride(schema: &[BlockPropertyDef], index: usize) -> u32 {
    schema[index + 1..].iter().fold(1u32, |acc, property| {
        acc.saturating_mul(u32::try_from(property.values.len()).unwrap_or(u32::MAX))
    })
}

fn port_state_property_in<'a>(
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
        let stride = port_property_stride(schema, index);
        let digit = usize::try_from(offset / stride).ok()? % candidate.values.len();
        return candidate.values.get(digit).map(String::as_str);
    }
    None
}

fn port_state_with_properties_in(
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
        let stride = port_property_stride(schema, index);
        let old_digit = usize::try_from(offset / stride).ok()? % property.values.len();
        offset = offset - u32::try_from(old_digit).ok()? * stride
            + u32::try_from(new_digit).ok()? * stride;
    }
    min_state.checked_add(u16::try_from(offset).ok()?)
}

impl RegistryProvider for PortTestProvider {
    fn metadata(&self) -> VersionMetadata {
        self.base.metadata()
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
        self.properties
            .iter()
            .find(|entry| entry.name == block_name)
            .map(|entry| entry.properties.as_slice())
    }

    fn state_property(&self, state: u16, property: &str) -> Option<&str> {
        let block = self.block_by_state(state)?;
        let entry = self
            .properties
            .iter()
            .find(|entry| entry.name == block.name)?;
        port_state_property_in(&entry.properties, entry.min_state, state, property)
    }

    fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
        let block = self.block_by_state(state)?;
        let entry = self
            .properties
            .iter()
            .find(|entry| entry.name == block.name)?;
        port_state_with_properties_in(&entry.properties, entry.min_state, state, properties)
    }

    fn item_by_name(&self, name: &str) -> Option<i32> {
        self.extra_items
            .iter()
            .find(|(extra_name, _)| extra_name == name)
            .map(|(_, id)| *id)
            .or_else(|| self.base.item_by_name(name))
    }

    fn item_name_by_id(&self, id: i32) -> Option<&str> {
        self.extra_items
            .iter()
            .find(|(_, extra_id)| *extra_id == id)
            .map(|(name, _)| name.as_str())
            .or_else(|| self.base.item_name_by_id(id))
    }

    fn entity_by_name(&self, name: &str) -> Option<i32> {
        self.base.entity_by_name(name)
    }

    fn menu_by_name(&self, name: &str) -> Option<i32> {
        self.base.menu_by_name(name)
    }

    fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
        self.base.block_tags()
    }

    fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
        self.base.item_tags()
    }

    fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
        self.base.core_registry_tags()
    }
}

fn port_regs() -> Arc<Version26_3Registries> {
    Arc::new(
        Version26_3Registries::from_provider(Arc::new(PortTestProvider::new()), true)
            .expect("port test registries"),
    )
}

fn port_world() -> (WorldState, Arc<Version26_3Registries>) {
    let regs = port_regs();
    (
        WorldState::new_with_registries(None, Arc::clone(&regs)),
        regs,
    )
}

fn port_block(regs: &Version26_3Registries, name: &str) -> u16 {
    regs.block_by_name(name)
        .unwrap_or_else(|| panic!("missing port test block {name}"))
        .default_state
}

fn port_entry(regs: &Version26_3Registries, name: &str) -> BlockRegistryEntry {
    regs.block_by_name(name)
        .unwrap_or_else(|| panic!("missing port test block {name}"))
}

fn port_wire_unpowered(regs: &Version26_3Registries) -> u16 {
    RedstoneWireState {
        east: WireConnection::None,
        north: WireConnection::None,
        power: 0,
        south: WireConnection::None,
        west: WireConnection::None,
    }
    .to_state_id_with(regs)
}

fn port_lamp_on(regs: &Version26_3Registries) -> u16 {
    regs.blocks.redstone_lamp.min_state
}

fn port_lamp_off(regs: &Version26_3Registries) -> u16 {
    regs.blocks.redstone_lamp.default_state
}

/// Unpowered lever per the legacy layout (powered digit 0 = on, 1 = off).
fn port_lever_off(regs: &Version26_3Registries) -> u16 {
    regs.blocks.lever.min_state + 1
}

fn port_temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("radbyte_sim_port_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn removing_support_breaks_redstone_and_updates_neighbors_once() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");
    let wire = port_wire_unpowered(&regs);
    assert!(world.set_block(0, 64, 0, stone));
    assert!(world.set_block(1, 64, 0, stone));
    assert!(world.set_block(0, 65, 0, wire));
    assert!(world.set_block(1, 65, 0, wire));
    sim.update_redstone_around_in(&mut world, DimensionId::Overworld, 0, 65, 0);
    assert!(world.set_block(0, 64, 0, 0));
    sim.on_block_changed(&mut world, 0, 64, 0, 0);
    let changes = sim.step(&mut world, 1);
    assert!(regs.is_air_state(world.get_block(0, 65, 0)));
    assert!(is_redstone_wire_with(world.get_block(1, 65, 0), &regs));
    assert!(
        changes
            .iter()
            .any(|&(_, x, y, z, s)| (x, y, z, s) == (0, 65, 0, 0))
    );
    assert_eq!(
        sim.take_support_drops(),
        vec![(DimensionId::Overworld, 0, 65, 0, regs.items.redstone)]
    );
    sim.step(&mut world, 2);
    assert!(sim.take_support_drops().is_empty());
}

#[test]
fn support_updates_floor_blocks_without_breaking_unrelated_neighbors() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");
    for (x, name) in [
        (0, "minecraft:torch"),
        (2, "minecraft:rail"),
        (4, "minecraft:stone_pressure_plate"),
    ] {
        let block = port_block(&regs, name);
        assert!(world.set_block(x, 64, 0, stone));
        assert!(world.set_block(x, 65, 0, block));
        assert!(world.set_block(x, 64, 0, 0));
        sim.on_block_changed(&mut world, x, 64, 0, 0);
    }
    let torch = port_block(&regs, "minecraft:torch");
    assert!(world.set_block(8, 64, 0, stone));
    assert!(world.set_block(8, 65, 0, torch));
    sim.step(&mut world, 1);
    for x in [0, 2, 4] {
        assert!(regs.is_air_state(world.get_block(x, 65, 0)));
    }
    assert_eq!(world.get_block(8, 65, 0), torch);
    assert_eq!(sim.take_support_drops().len(), 3);
    sim.step(&mut world, 2);
    assert!(sim.take_support_drops().is_empty());
}

#[test]
fn gravity_blocks_include_red_sand_powder_and_water() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let red_sand = port_block(&regs, "minecraft:red_sand");
    let powder = port_block(&regs, "minecraft:white_concrete_powder");
    let concrete = port_block(&regs, "minecraft:white_concrete");
    let gravel = port_block(&regs, "minecraft:gravel");
    let bedrock = port_block(&regs, "minecraft:bedrock");
    let water = port_block(&regs, "minecraft:water");
    for (x, block) in [(2, red_sand), (5, powder), (8, gravel)] {
        assert!(world.set_block(x, 63, 2, bedrock));
        assert!(world.set_block(x, 64, 2, water));
        assert!(world.set_block(x, 65, 2, block));
        sim.on_block_changed(&mut world, x, 65, 2, 0);
    }
    for tick in 1..=20 {
        sim.step(&mut world, tick);
        sim.tick_falling_blocks(&mut world, tick);
    }
    assert_eq!(world.get_block(2, 64, 2), red_sand);
    assert_eq!(world.get_block(5, 64, 2), concrete);
    assert_eq!(world.get_block(8, 64, 2), gravel);
}

#[test]
fn simulation_area_handles_boundaries_players_and_dimensions() {
    let area = SimulationArea::new(
        1,
        [
            (DimensionId::Overworld, -0.01, 0.0),
            (DimensionId::Nether, 160.0, 0.0),
        ],
    );
    assert!(area.contains_block(DimensionId::Overworld, -32, 0));
    assert!(area.contains_block(DimensionId::Overworld, 15, 31));
    assert!(!area.contains_block(DimensionId::Overworld, 16, 0));
    assert!(area.contains_block(DimensionId::Nether, 160, 0));
    assert!(!area.contains_block(DimensionId::End, 160, 0));
    assert!(!SimulationArea::new(1, []).contains_block(DimensionId::Overworld, 0, 0));
}

#[test]
fn furnace_filter_pauses_and_resumes_without_losing_state() {
    let regs = port_regs();
    let provider = regs.provider();
    let mut store = FurnaceStore::default();
    let furnace = FurnaceEntity {
        burn_time: 10,
        ..Default::default()
    };
    store.insert_in(DimensionId::Overworld, 0, 64, 0, furnace.clone());
    store.insert_in(DimensionId::Overworld, 160, 64, 0, furnace);
    let area = SimulationArea::new(1, [(DimensionId::Overworld, 0.0, 0.0)]);
    store.tick_in_area_with(&area, provider.as_ref());
    assert_eq!(
        store
            .get_in(DimensionId::Overworld, 0, 64, 0)
            .unwrap()
            .burn_time,
        9
    );
    assert_eq!(
        store
            .get_in(DimensionId::Overworld, 160, 64, 0)
            .unwrap()
            .burn_time,
        10
    );
    let area = SimulationArea::new(1, [(DimensionId::Overworld, 160.0, 0.0)]);
    store.tick_in_area_with(&area, provider.as_ref());
    assert_eq!(
        store
            .get_in(DimensionId::Overworld, 160, 64, 0)
            .unwrap()
            .burn_time,
        9
    );
}

#[test]
fn gravity_sand_falls_until_solid_ground() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let bedrock = port_block(&regs, "minecraft:bedrock");
    let sand = port_block(&regs, "minecraft:sand");

    // Bedrock ground is at y=63, so y=64, 65, 66 are air.
    assert!(world.set_block(2, 63, 2, bedrock));
    assert!(world.set_block(2, 66, 2, sand));
    sim.on_block_changed(&mut world, 2, 66, 2, 0);

    for t in 1..=20u64 {
        sim.step(&mut world, t);
        sim.tick_falling_blocks(&mut world, t);
    }
    assert_eq!(world.get_block(2, 66, 2), 0);
    assert_eq!(world.get_block(2, 65, 2), 0);
    assert_eq!(world.get_block(2, 64, 2), sand);
}

#[test]
fn water_spreads_down_and_horizontally_bounded() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let bedrock = port_block(&regs, "minecraft:bedrock");
    let water = port_entry(&regs, "minecraft:water");

    for x in 3..=8 {
        assert!(world.set_block(x, 63, 5, bedrock));
    }
    assert!(world.set_block(5, 65, 5, water.min_state));
    sim.on_block_changed(&mut world, 5, 65, 5, 0);

    for t in 1..=30u64 {
        sim.step(&mut world, t);
    }
    // Current fluid semantics (see the inline fluid test): after 30 ticks
    // the source column and both horizontal neighbours have settled into
    // level-8 falling water (the neighbours first spread sideways at
    // y=65, then fall to y=64).
    assert_eq!(world.get_block(5, 64, 5), water.min_state + 8);
    assert_eq!(world.get_block(6, 64, 5), water.min_state + 8);
    assert_eq!(world.get_block(4, 64, 5), water.min_state + 8);
    // Bounded spread does not flood 10 blocks away
    assert_eq!(world.get_block(15, 64, 5), 0);
}

#[test]
fn crop_grows_deterministically_to_maturity() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let wheat = port_entry(&regs, "minecraft:wheat");

    assert!(world.set_block(3, 64, 3, wheat.min_state));
    sim.on_block_changed(&mut world, 3, 64, 3, 0);

    for t in 1..=200u64 {
        sim.step(&mut world, t);
    }
    assert_eq!(world.get_block(3, 64, 3), wheat.max_state);
}

#[test]
fn furnace_smelts_and_resumes_after_reload() {
    let dir = port_temp_dir("furnace_reload");
    let regs = port_regs();
    let provider = regs.provider();
    let cobblestone = regs
        .item_by_name("minecraft:cobblestone")
        .expect("cobblestone item");
    let stone_item = regs.item_by_name("minecraft:stone").expect("stone item");
    let any_area = SimulationArea::all_active();

    let mut store = FurnaceStore::default();
    store.insert(
        1,
        64,
        1,
        FurnaceEntity {
            input_item: cobblestone,
            input_count: 2,
            fuel_item: regs.items.oak_planks,
            fuel_count: 1,
            output_item: 0,
            output_count: 0,
            burn_time: 0,
            cook_progress: 0,
            ..Default::default()
        },
    );

    // Run 100 ticks (halfway through first smelt), then persist
    for _ in 0..100 {
        store.tick_in_area_with(&any_area, provider.as_ref());
    }
    let (rev, snap) = store.snapshot_if_dirty().unwrap();
    FurnaceStore::write_snapshot_atomic(&dir, &snap).unwrap();
    store.mark_saved(rev);

    // Reload and run 105 more ticks -> first stone completes
    let mut reloaded = FurnaceStore::load_from_dir(&dir);
    for _ in 0..105 {
        reloaded.tick_in_area_with(&any_area, provider.as_ref());
    }
    let f = reloaded.get(1, 64, 1).unwrap();
    assert_eq!(
        f.output_slot(),
        SimpleSlot {
            count: 1,
            item_id: stone_item
        }
    );
    assert_eq!(f.input_count, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn redstone_lever_propagates_power_and_tnt_carves_crater() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let wire = port_wire_unpowered(&regs);
    let lamp_on = port_lamp_on(&regs);
    let lamp_off = port_lamp_off(&regs);

    world.set_block(0, 64, 0, port_lever_off(&regs));
    world.set_block(1, 64, 0, wire);
    world.set_block(2, 64, 0, wire);
    world.set_block(3, 64, 0, lamp_off);

    let on_updates = sim.toggle_lever(&mut world, 0, 64, 0);
    assert!(on_updates.contains(&(3, 64, 0, lamp_on)));
    let wire2 = RedstoneWireState::from_state_id_with(world.get_block(2, 64, 0), &regs).unwrap();
    assert_eq!(wire2.power, 14);
    assert_eq!(wire2.west, WireConnection::Side);
    assert_eq!(wire2.east, WireConnection::Side);
    assert_eq!(world.get_block(3, 64, 0), lamp_on);

    let off_updates = sim.toggle_lever(&mut world, 0, 64, 0);
    assert!(off_updates.contains(&(3, 64, 0, lamp_off)));
    assert_eq!(world.get_block(3, 64, 0), lamp_off);

    // Explicit stone floor: generated flat terrain here is bedrock, which
    // `detonate_tnt_in` deliberately preserves.
    world.set_block(10, 63, 10, port_block(&regs, "minecraft:stone"));
    world.set_block(10, 64, 10, port_block(&regs, "minecraft:tnt"));
    let blast = WorldSim::detonate_tnt(&mut world, 10, 64, 10, 2);
    assert!(!blast.is_empty());
    assert_eq!(world.get_block(10, 64, 10), 0);
    assert_eq!(world.get_block(10, 63, 10), 0);
}

#[test]
fn redstone_wire_shapes_straight_corner_t_junction_and_diagonal_isolation() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let wire = port_wire_unpowered(&regs);

    // Diagonal isolation: (0, 64, 0) and (1, 64, 1) must not connect.
    world.set_block(0, 64, 0, wire);
    world.set_block(1, 64, 1, wire);
    sim.update_redstone_around_in(&mut world, DimensionId::Overworld, 0, 64, 0);
    sim.update_redstone_around_in(&mut world, DimensionId::Overworld, 1, 64, 1);
    let diag_a = RedstoneWireState::from_state_id_with(world.get_block(0, 64, 0), &regs).unwrap();
    let diag_b = RedstoneWireState::from_state_id_with(world.get_block(1, 64, 1), &regs).unwrap();
    assert_eq!(
        (diag_a.east, diag_a.north, diag_a.south, diag_a.west),
        (
            WireConnection::None,
            WireConnection::None,
            WireConnection::None,
            WireConnection::None
        )
    );
    assert_eq!(
        (diag_b.east, diag_b.north, diag_b.south, diag_b.west),
        (
            WireConnection::None,
            WireConnection::None,
            WireConnection::None,
            WireConnection::None
        )
    );

    // Straight line along X: (10, 64, 0), (11, 64, 0), (12, 64, 0)
    world.set_block(10, 64, 0, wire);
    world.set_block(11, 64, 0, wire);
    world.set_block(12, 64, 0, wire);
    sim.update_redstone_around_in(&mut world, DimensionId::Overworld, 11, 64, 0);
    let straight =
        RedstoneWireState::from_state_id_with(world.get_block(11, 64, 0), &regs).unwrap();
    assert_eq!(straight.east, WireConnection::Side);
    assert_eq!(straight.west, WireConnection::Side);
    assert_eq!(straight.north, WireConnection::None);
    assert_eq!(straight.south, WireConnection::None);

    // Corner + T-junction: add (11, 64, -1) (north of 11,64,0) -> T-junction at (11,64,0)
    world.set_block(11, 64, -1, wire);
    sim.update_redstone_around_in(&mut world, DimensionId::Overworld, 11, 64, -1);
    let tjunc = RedstoneWireState::from_state_id_with(world.get_block(11, 64, 0), &regs).unwrap();
    assert_eq!(tjunc.east, WireConnection::Side);
    assert_eq!(tjunc.west, WireConnection::Side);
    assert_eq!(tjunc.north, WireConnection::Side);
    assert_eq!(tjunc.south, WireConnection::None);
}

#[test]
fn redstone_wire_step_up_and_step_down_connections_and_power() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let wire = port_wire_unpowered(&regs);
    let stone = port_block(&regs, "minecraft:stone");

    // Lever at (-1, 64, 0), wire at (0, 64, 0), solid stone at (1, 64, 0), wire at (1, 65, 0)
    world.set_block(-1, 64, 0, port_lever_off(&regs));
    world.set_block(0, 64, 0, wire);
    world.set_block(1, 64, 0, stone);
    world.set_block(1, 65, 0, wire);

    sim.toggle_lever(&mut world, -1, 64, 0);
    let lower = RedstoneWireState::from_state_id_with(world.get_block(0, 64, 0), &regs).unwrap();
    let upper = RedstoneWireState::from_state_id_with(world.get_block(1, 65, 0), &regs).unwrap();
    assert_eq!(lower.east, WireConnection::Up);
    assert_eq!(lower.power, 15);
    assert_eq!(upper.west, WireConnection::Side);
    assert_eq!(upper.power, 14);
}

#[test]
fn redstone_wire_power_attenuation_0_to_15() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let wire = port_wire_unpowered(&regs);

    world.set_block(0, 64, 0, port_lever_off(&regs));
    for x in 1..=16 {
        world.set_block(x, 64, 0, wire);
    }
    sim.toggle_lever(&mut world, 0, 64, 0);

    for x in 1..=15 {
        let w = RedstoneWireState::from_state_id_with(world.get_block(x, 64, 0), &regs).unwrap();
        assert_eq!(w.power, (16 - x) as u8, "unexpected power at x={x}");
    }
    let w16 = RedstoneWireState::from_state_id_with(world.get_block(16, 64, 0), &regs).unwrap();
    assert_eq!(w16.power, 0);
}

#[test]
fn redstone_wire_multi_source_and_cycle_keeps_power_when_one_turns_off() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let wire = port_wire_unpowered(&regs);
    let lever_off = port_lever_off(&regs);

    // 2x2 wire loop at (1,64,0), (2,64,0), (2,64,1), (1,64,1)
    // Lever A at (0,64,0), Lever B at (3,64,1)
    world.set_block(0, 64, 0, lever_off);
    world.set_block(3, 64, 1, lever_off);
    world.set_block(1, 64, 0, wire);
    world.set_block(2, 64, 0, wire);
    world.set_block(2, 64, 1, wire);
    world.set_block(1, 64, 1, wire);

    sim.toggle_lever(&mut world, 0, 64, 0);
    sim.toggle_lever(&mut world, 3, 64, 1);
    assert!(
        RedstoneWireState::from_state_id_with(world.get_block(1, 64, 0), &regs)
            .unwrap()
            .power
            > 0
    );
    assert!(
        RedstoneWireState::from_state_id_with(world.get_block(2, 64, 1), &regs)
            .unwrap()
            .power
            > 0
    );

    // Turn off Lever A: loop must remain powered by Lever B
    sim.toggle_lever(&mut world, 0, 64, 0);
    assert!(
        RedstoneWireState::from_state_id_with(world.get_block(1, 64, 0), &regs)
            .unwrap()
            .power
            > 0
    );

    // Turn off Lever B: loop must unpower
    sim.toggle_lever(&mut world, 3, 64, 1);
    assert_eq!(
        RedstoneWireState::from_state_id_with(world.get_block(1, 64, 0), &regs)
            .unwrap()
            .power,
        0
    );
}

#[test]
fn redstone_wire_cross_dimension_isolation_and_negative_coords() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let wire = port_wire_unpowered(&regs);

    world.set_block_in(DimensionId::Overworld, -2, 64, -1, port_lever_off(&regs));
    world.set_block_in(DimensionId::Overworld, -1, 64, -1, wire);
    world.set_block_in(DimensionId::Nether, -1, 64, -1, wire);

    sim.toggle_lever_in(&mut world, DimensionId::Overworld, -2, 64, -1);
    assert_eq!(
        RedstoneWireState::from_state_id_with(
            world.get_block_in(DimensionId::Overworld, -1, 64, -1),
            &regs,
        )
        .unwrap()
        .power,
        15
    );
    assert_eq!(
        RedstoneWireState::from_state_id_with(
            world.get_block_in(DimensionId::Nether, -1, 64, -1),
            &regs,
        )
        .unwrap()
        .power,
        0
    );
}

#[test]
fn wall_torch_drops_when_supporting_wall_is_broken() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");
    let torch_item = regs.item_by_name("minecraft:torch").expect("torch item");

    // Facing=north (min_state) -> attached to south (z + 1)
    let wall_torch = port_entry(&regs, "minecraft:wall_torch").min_state;
    world.set_block(0, 64, 1, stone); // stone wall at z=1
    world.set_block(0, 64, 0, wall_torch);

    // Break the supporting wall at (0, 64, 1)
    world.set_block(0, 64, 1, 0);
    sim.on_block_changed(&mut world, 0, 64, 1, 0);
    let updates = sim.step(&mut world, 1);
    assert!(updates.contains(&(DimensionId::Overworld, 0, 64, 0, 0)));
    assert_eq!(world.get_block(0, 64, 0), 0);
    let drops = sim.take_support_drops();
    assert_eq!(drops.len(), 1);
    assert_eq!(drops[0].4, torch_item);
}

#[test]
fn button_press_powers_redstone_and_releases_after_delay() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let wire = port_wire_unpowered(&regs);
    let lamp_on = port_lamp_on(&regs);
    let lamp_off = port_lamp_off(&regs);

    // Unpowered stone button per the legacy layout (powered digit 1 = off).
    let button_min = port_entry(&regs, "minecraft:stone_button").min_state;
    let stone_btn = button_min + 1;
    world.set_block(0, 64, 0, stone_btn);
    world.set_block(1, 64, 0, wire);
    world.set_block(2, 64, 0, lamp_off);

    let on_updates = sim.press_button_in(&mut world, DimensionId::Overworld, 0, 64, 0, 10);
    assert!(!on_updates.is_empty());
    assert_eq!(
        button_is_powered_with(world.get_block(0, 64, 0), &regs),
        Some(true)
    );
    assert_eq!(world.get_block(2, 64, 0), lamp_on);

    // Before 20 ticks: still powered
    sim.step(&mut world, 25);
    assert_eq!(
        button_is_powered_with(world.get_block(0, 64, 0), &regs),
        Some(true)
    );

    // At tick 30 (10 + 20): releases and turns off lamp
    sim.step(&mut world, 30);
    assert_eq!(
        button_is_powered_with(world.get_block(0, 64, 0), &regs),
        Some(false)
    );
    assert_eq!(world.get_block(2, 64, 0), lamp_off);
}

#[test]
fn door_trapdoor_and_fence_gate_toggle_open() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();

    // Legacy layout: closed upper = min+2, closed lower = min+8+2.
    let door_min = port_entry(&regs, "minecraft:oak_door").min_state;
    let door_upper = door_min + 2;
    let door_lower = door_min + 8 + 2;
    world.set_block(0, 64, 0, door_lower);
    world.set_block(0, 65, 0, door_upper);
    let door_updates = sim.toggle_openable_in(&mut world, DimensionId::Overworld, 0, 64, 0);
    assert_eq!(door_updates.len(), 2);
    assert_eq!(world.get_block(0, 64, 0), door_min + 8);
    assert_eq!(world.get_block(0, 65, 0), door_min);

    let trap = port_block(&regs, "minecraft:oak_trapdoor");
    world.set_block(2, 64, 0, trap);
    let trap_updates = sim.toggle_openable_in(&mut world, DimensionId::Overworld, 2, 64, 0);
    assert_eq!(trap_updates.len(), 1);
    assert_ne!(world.get_block(2, 64, 0), trap);

    let gate = port_block(&regs, "minecraft:oak_fence_gate");
    world.set_block(4, 64, 0, gate);
    let gate_updates = sim.toggle_openable_in(&mut world, DimensionId::Overworld, 4, 64, 0);
    assert_eq!(gate_updates.len(), 1);
    assert_ne!(world.get_block(4, 64, 0), gate);
}

#[test]
fn piston_push_and_sticky_piston_pull() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");

    // Sticky piston facing east, unextended (facing_idx = 1 -> min + 6 + 1)
    let sticky_min = port_entry(&regs, "minecraft:sticky_piston").min_state;
    let sticky_east = sticky_min + 6 + 1;
    world.set_block(0, 64, 0, sticky_east);
    world.set_block(1, 64, 0, stone);
    world.set_block(-1, 64, 0, port_lever_off(&regs));

    // Power lever -> piston extends and pushes stone to x=2
    sim.toggle_lever_in(&mut world, DimensionId::Overworld, -1, 64, 0);
    sim.update_piston_at_in(&mut world, DimensionId::Overworld, 0, 64, 0);
    assert_eq!(world.get_block(0, 64, 0), sticky_min + 1); // extended
    assert_eq!(
        regs.block_by_state(world.get_block(1, 64, 0))
            .map(|b| b.name),
        Some("minecraft:piston_head".to_owned())
    );
    assert_eq!(world.get_block(2, 64, 0), stone);

    // Unpower lever -> sticky piston retracts and pulls stone back to x=1
    sim.toggle_lever_in(&mut world, DimensionId::Overworld, -1, 64, 0);
    sim.update_piston_at_in(&mut world, DimensionId::Overworld, 0, 64, 0);
    assert_eq!(world.get_block(0, 64, 0), sticky_east);
    assert_eq!(world.get_block(1, 64, 0), stone);
    assert_eq!(world.get_block(2, 64, 0), 0);
}

#[test]
fn piston_repeater_indirect_power_and_partner_cleanup() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");

    let piston_min = port_entry(&regs, "minecraft:piston").min_state;
    let piston_east = piston_min + 6 + 1;
    world.set_block(0, 64, 0, piston_east);
    world.set_block(1, 64, 0, stone); // stone in front

    // Powered repeater at (-1, 64, 0) whose output faces east toward the
    // piston. Current facing semantics: `facing` names the input (back)
    // side, so facing=west (2) outputs east. Legacy layout:
    // delay=1 (0*16), facing=west (2*4), locked=false (2), powered=true (0)
    // => min + 10.
    let rep_min = port_entry(&regs, "minecraft:repeater").min_state;
    world.set_block(-1, 64, 0, rep_min + 10);
    sim.update_redstone_around_in(&mut world, DimensionId::Overworld, -1, 64, 0);
    assert_eq!(world.get_block(0, 64, 0), piston_min + 1); // extended
    assert_eq!(world.get_block(2, 64, 0), stone); // pushed stone

    let head_state = world.get_block(1, 64, 0);
    assert_eq!(
        piston_partner_pos(piston_min + 1, 0, 64, 0, &regs),
        Some((1, 64, 0))
    );
    assert_eq!(
        piston_partner_pos(head_state, 1, 64, 0, &regs),
        Some((0, 64, 0))
    );

    // Unpower repeater and test indirect power via solid block + lever
    world.set_block(-1, 64, 0, 0);
    sim.update_redstone_around_in(&mut world, DimensionId::Overworld, -1, 64, 0);
    assert_eq!(world.get_block(0, 64, 0), piston_east);

    world.set_block(-1, 64, 0, stone); // solid stone next to piston
    world.set_block(-2, 64, 0, port_lever_off(&regs));
    sim.toggle_lever_in(&mut world, DimensionId::Overworld, -2, 64, 0);
    assert_eq!(world.get_block(0, 64, 0), piston_min + 1); // indirectly powered!
}

#[test]
fn orient_block_on_place_handles_pistons_stairs_furnace_lever_and_wall_torch() {
    let regs = port_regs();
    let furnace = port_entry(&regs, "minecraft:furnace");
    // Player looking south (yaw=0) -> furnace faces north (min + 0*2 + 1)
    assert_eq!(
        orient_block_on_place_with(furnace.default_state, 0.0, 0.0, 1, 0.5, &regs),
        furnace.min_state + 1
    );
    // Player looking north (yaw=180) -> furnace faces south (min + 1*2 + 1)
    assert_eq!(
        orient_block_on_place_with(furnace.default_state, 180.0, 0.0, 1, 0.5, &regs),
        furnace.min_state + 3
    );

    // Piston looking down (pitch=80) -> piston faces up (4)
    let piston = port_entry(&regs, "minecraft:piston");
    assert_eq!(
        orient_block_on_place_with(piston.default_state, 0.0, 80.0, 1, 0.5, &regs),
        piston.min_state + 6 + 4
    );

    // Torch placed on north face (face=2) -> wall_torch facing north
    let torch = port_entry(&regs, "minecraft:torch");
    let wall_torch = port_entry(&regs, "minecraft:wall_torch");
    assert_eq!(
        orient_block_on_place_with(torch.default_state, 0.0, 0.0, 2, 0.5, &regs),
        wall_torch.min_state
    );
}

#[test]
fn simulation_area_suspend_resume_nonblocking_tickets_and_persistence() {
    let dir = port_temp_dir("sim_area");
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");
    let sand = port_block(&regs, "minecraft:sand");

    // Active sand in chunk (0, 0) and inactive sand in far chunk (40, 40) + negative chunk (-2, -2)
    world.set_block(2, 66, 2, sand);
    world.set_block(2, 65, 2, 0);
    world.set_block(2, 64, 2, stone);
    sim.on_block_changed_in(&mut world, DimensionId::Overworld, 2, 66, 2, 0);

    world.set_block(-20, 66, -20, sand);
    world.set_block(-20, 65, -20, 0);
    world.set_block(-20, 64, -20, stone);
    sim.on_block_changed_in(&mut world, DimensionId::Overworld, -20, 66, -20, 0);

    // Flood 300 due tasks into an inactive chunk (100, 100) without loading chunk (100, 100)!
    let loaded_before = world.loaded_chunk_count();
    for i in 0..300 {
        sim.push(ScheduledEntry {
            due_tick: 2,
            dim: DimensionId::Overworld,
            x: 1600 + (i % 16),
            y: 65 + (i / 16),
            z: 1600,
            action: SimAction::CropGrow,
        });
    }

    // Player at (0.5, 0.5) with radius=1: chunk (0,0) active; (-2,-2) and (100,100) inactive
    let area_p1 = SimulationArea::new(1, [(DimensionId::Overworld, 0.5, 0.5)]);
    assert!(area_p1.contains_chunk(DimensionId::Overworld, -1, -1));
    assert!(!area_p1.contains_chunk(DimensionId::Overworld, -2, -2));
    assert!(!area_p1.contains_chunk(DimensionId::Nether, 0, 0));

    // Step ticks 1..=3: active sand falls, 300 inactive tasks are suspended WITHOUT loading chunk (100,100)
    // and WITHOUT blocking active sand at (2, 66, 2)!
    for t in 1..=12 {
        sim.step_in_area(&mut world, t, &area_p1);
        sim.tick_falling_blocks(&mut world, t);
    }
    assert_eq!(world.loaded_chunk_count(), loaded_before);
    assert_eq!(world.get_block(2, 65, 2), sand);
    assert_eq!(world.get_block(-20, 66, -20), sand);
    assert!(sim.suspended_count() >= 301);

    // Save sim_queue.json, reload from disk, and verify suspended tasks survive restart
    let (rev, snap) = sim.snapshot_if_dirty(3).unwrap();
    WorldSim::write_snapshot_atomic(&dir, &snap).unwrap();
    sim.mark_saved(rev);

    let mut reloaded = WorldSim::load_from_dir(&dir);
    assert_eq!(reloaded.suspended_count(), sim.suspended_count());

    // Move player near (-20, -20): suspended sand at (-20, 66, -20) resumes and falls!
    let area_neg = SimulationArea::new(1, [(DimensionId::Overworld, -20.5, -20.5)]);
    for t in 4..=15 {
        reloaded.step_in_area(&mut world, t, &area_neg);
        reloaded.tick_falling_blocks(&mut world, t);
    }
    assert_eq!(world.get_block(-20, 65, -20), sand);

    // Ticket keeps Nether chunk (0, 0) active even with no players
    let ticket_area = SimulationArea::new(1, []).with_tickets([SimulationTicket {
        dimension: DimensionId::Nether,
        chunk_x: 0,
        chunk_z: 0,
        radius: 0,
    }]);
    assert!(!ticket_area.is_empty());
    assert!(ticket_area.contains_chunk(DimensionId::Nether, 0, 0));
    assert!(!ticket_area.contains_chunk(DimensionId::Overworld, 0, 0));

    // Corrupt sim_queue.json is quarantined safely
    std::fs::write(dir.join("sim_queue.json"), b"{not valid json").unwrap();
    let recovered = WorldSim::load_from_dir(&dir);
    assert_eq!(recovered.pending_count(), 0);
    assert!(dir.join("sim_queue.json.corrupt").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn furnace_pauses_outside_simulation_area_and_resumes_inside() {
    let regs = port_regs();
    let provider = regs.provider();
    let mut store = FurnaceStore::default();
    store.insert_in(
        DimensionId::Overworld,
        40,
        64,
        0,
        FurnaceEntity {
            input_item: regs
                .item_by_name("minecraft:cobblestone")
                .expect("cobblestone item"),
            input_count: 1,
            fuel_item: regs.items.coal,
            fuel_count: 1,
            ..Default::default()
        },
    );
    // Chunk (2, 0) at x=40; player at (0.5, 0.5) with radius=1 covers chunks -1..=1
    let far = SimulationArea::new(1, [(DimensionId::Overworld, 0.5, 0.5)]);
    for _ in 0..50 {
        store.tick_in_area_with(&far, provider.as_ref());
    }
    let paused = store.get_in(DimensionId::Overworld, 40, 64, 0).unwrap();
    assert_eq!(paused.cook_progress, 0);
    assert_eq!(paused.burn_time, 0);

    // Second player near (40.5, 0.5) overlaps/activates chunk (2, 0)
    let near = SimulationArea::new(
        1,
        [
            (DimensionId::Overworld, 0.5, 0.5),
            (DimensionId::Overworld, 40.5, 0.5),
        ],
    );
    for _ in 0..200 {
        store.tick_in_area_with(&near, provider.as_ref());
    }
    let done = store.get_in(DimensionId::Overworld, 40, 64, 0).unwrap();
    assert_eq!(done.output_count, 1);
}

#[test]
fn repeater_delays_signal_and_cycles_delay() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");
    for x in 0..=4 {
        world.set_block(x, 63, 0, stone);
    }
    // Repeater at (2, 64, 0) with its back (input) to the west and output
    // east toward the wire at x=3. Current facing semantics name the input
    // side, so facing=west (2): legacy layout delay=1 (0*16), facing=west
    // (2*4), locked=false (2), powered=false (1) => min + 11.
    let rep_min = port_entry(&regs, "minecraft:repeater").min_state;
    let rep_default = rep_min + 11;
    assert_eq!(
        repeater_info_with(rep_default, &regs),
        Some((1, 2, false, false))
    );
    world.set_block(2, 64, 0, rep_default);
    // Output wire at (3, 64, 0)
    world.set_block(
        3,
        64,
        0,
        RedstoneWireState {
            east: WireConnection::Side,
            north: WireConnection::Side,
            power: 0,
            south: WireConnection::Side,
            west: WireConnection::Side,
        }
        .to_state_id_with(&regs),
    );
    // Power source at back (1, 64, 0)
    let redstone_block = port_block(&regs, "minecraft:redstone_block");
    world.set_block(1, 64, 0, redstone_block);
    sim.on_block_changed(&mut world, 2, 64, 0, 1);

    // Before 2 ticks have passed, repeater and output wire are still unpowered
    sim.step(&mut world, 2);
    assert_eq!(world.get_block(2, 64, 0), rep_default);
    assert_eq!(
        RedstoneWireState::from_state_id_with(world.get_block(3, 64, 0), &regs)
            .unwrap()
            .power,
        0
    );

    // At tick 3 (1 + 1*2), repeater turns on and powers output wire to 15
    sim.step(&mut world, 3);
    assert_eq!(
        repeater_info_with(world.get_block(2, 64, 0), &regs),
        Some((1, 2, false, true))
    );
    assert_eq!(
        RedstoneWireState::from_state_id_with(world.get_block(3, 64, 0), &regs)
            .unwrap()
            .power,
        15
    );

    // Cycle delay: 1 -> 2 -> 3 -> 4 -> 1
    let d2 = sim
        .repeater_cycle_delay_in(&mut world, DimensionId::Overworld, 2, 64, 0)
        .unwrap();
    assert_eq!(repeater_info_with(d2, &regs), Some((2, 2, false, true)));
    let d3 = sim
        .repeater_cycle_delay_in(&mut world, DimensionId::Overworld, 2, 64, 0)
        .unwrap();
    assert_eq!(repeater_info_with(d3, &regs), Some((3, 2, false, true)));
    let d4 = sim
        .repeater_cycle_delay_in(&mut world, DimensionId::Overworld, 2, 64, 0)
        .unwrap();
    assert_eq!(repeater_info_with(d4, &regs), Some((4, 2, false, true)));
    let d1 = sim
        .repeater_cycle_delay_in(&mut world, DimensionId::Overworld, 2, 64, 0)
        .unwrap();
    assert_eq!(repeater_info_with(d1, &regs), Some((1, 2, false, true)));
}

#[test]
fn falling_block_breaks_into_item_when_landing_on_non_supporting_block() {
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");
    let torch = port_block(&regs, "minecraft:torch");
    let sand = port_block(&regs, "minecraft:sand");
    assert!(world.set_block(4, 63, 4, stone));
    assert!(world.set_block(4, 64, 4, torch));
    assert!(world.set_block(4, 67, 4, sand));
    sim.on_block_changed(&mut world, 4, 67, 4, 0);

    for tick in 1..=30 {
        sim.step(&mut world, tick);
        sim.tick_falling_blocks(&mut world, tick);
    }

    assert_eq!(world.get_block(4, 64, 4), torch);
    assert_eq!(world.get_block(4, 65, 4), 0);
    let drops = sim.take_support_drops();
    let sand_item = regs.item_by_name("minecraft:sand").expect("sand item");
    assert!(
        drops
            .iter()
            .any(|&(dim, x, y, z, item_id)| dim == DimensionId::Overworld
                && x == 4
                && y == 64
                && z == 4
                && item_id == sand_item),
        "expected sand item drop at torch position, got {drops:?}"
    );
}

#[test]
fn falling_block_persists_across_sim_snapshot_reload() {
    let dir = port_temp_dir("falling_persist");
    let (mut world, regs) = port_world();
    let mut sim = WorldSim::default();
    let stone = port_block(&regs, "minecraft:stone");
    let sand = port_block(&regs, "minecraft:sand");
    assert!(world.set_block(2, 64, 2, stone));
    assert!(world.set_block(2, 75, 2, sand));
    sim.on_block_changed(&mut world, 2, 75, 2, 0);

    for tick in 1..=5 {
        sim.step(&mut world, tick);
        sim.tick_falling_blocks(&mut world, tick);
    }
    assert_eq!(sim.falling_blocks.len(), 1);
    assert_eq!(world.get_block(2, 75, 2), 0);

    let (rev, snap) = sim
        .snapshot_if_dirty(5)
        .expect("mid-air falling block should mark sim dirty");
    WorldSim::write_snapshot_atomic(&dir, &snap).unwrap();
    sim.mark_saved(rev);

    let mut reloaded = WorldSim::load_from_dir(&dir);
    assert_eq!(reloaded.falling_blocks.len(), 1);
    for tick in 6..=40 {
        reloaded.step(&mut world, tick);
        reloaded.tick_falling_blocks(&mut world, tick);
    }
    assert_eq!(world.get_block(2, 65, 2), sand);

    let _ = std::fs::remove_dir_all(&dir);
}
