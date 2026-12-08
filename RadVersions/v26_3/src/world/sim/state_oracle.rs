//! Golden-fixture differential harness for block state transitions.
//!
//! Scenarios are JSON fixtures describing a series of placement/break/tick
//! steps and the expected `(x, y, z) -> { block, properties }` result. The
//! runner applies the same input to the 26.3 simulation and reports the first
//! property-level difference as `expected prop != actual prop`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Deserialize;

use crate::registries::Version26_3Registries;
use crate::world::WorldState;
use crate::world::sim::{
    TwoBlockPlacement, WorldSim, door_hinge_at, orient_block_on_place_with,
    orient_two_block_placement, two_block_companion,
};
use crate::world::worldgen::DimensionId;

/// One golden scenario file.
#[derive(Debug, Clone, Deserialize)]
pub struct StateScenario {
    /// Human-readable scenario name.
    pub name: String,
    /// Ordered interaction steps.
    pub steps: Vec<OracleStep>,
    /// Expected final block states.
    #[serde(default)]
    pub expected: Vec<ExpectedBlockState>,
}

/// A single interaction step.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum OracleStep {
    /// Orients `block` as if a player placed it (yaw/pitch/face/cursor).
    Place {
        /// Namespaced block name.
        block: String,
        /// World position.
        pos: [i32; 3],
        /// Player yaw in degrees.
        #[serde(default)]
        yaw: f32,
        /// Player pitch in degrees.
        #[serde(default)]
        pitch: f32,
        /// Clicked face (`0=down, 1=up, 2=north, 3=south, 4=west, 5=east`).
        #[serde(default = "default_face")]
        face: i32,
        /// Cursor Y within the clicked block (`0.0..=1.0`).
        #[serde(default = "default_cursor")]
        cursor_y: f32,
        /// Property overrides applied after orientation.
        #[serde(default)]
        properties: BTreeMap<String, String>,
    },
    /// Writes the block's default state without placement orientation.
    Set {
        /// Namespaced block name.
        block: String,
        /// World position.
        pos: [i32; 3],
        /// Property overrides applied to the default state.
        #[serde(default)]
        properties: BTreeMap<String, String>,
    },
    /// Removes the block at `pos`.
    Break {
        /// World position.
        pos: [i32; 3],
    },
    /// Runs scheduled simulation ticks.
    Tick {
        /// Number of ticks to run.
        #[serde(default = "default_ticks")]
        ticks: u32,
    },
    /// Asserts block states at the current point in the scenario.
    Check {
        /// Expected block states.
        expected: Vec<ExpectedBlockState>,
    },
}

fn default_face() -> i32 {
    1
}

fn default_cursor() -> f32 {
    0.5
}

fn default_ticks() -> u32 {
    2
}

/// Expected final state at one position.
#[derive(Debug, Clone, Deserialize)]
pub struct ExpectedBlockState {
    /// World position.
    pub pos: [i32; 3],
    /// Expected namespaced block name.
    pub block: String,
    /// Expected property values (subset of the block's properties).
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

impl StateScenario {
    /// Parses a scenario from JSON bytes.
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("invalid scenario JSON: {e}"))
    }
}

/// Describes `state` as `block[prop=value,...]` for diagnostics.
fn describe_state(state: u16, regs: &Version26_3Registries) -> String {
    let Some(block) = regs.block_by_state(state) else {
        return format!("state:{state}");
    };
    let mut out = block.name.clone();
    if let Some(schema) = regs.block_properties(&block.name) {
        let props: Vec<String> = schema
            .iter()
            .filter_map(|property| {
                regs.state_property(state, &property.name)
                    .map(|value| format!("{}={value}", property.name))
            })
            .collect();
        if !props.is_empty() {
            out.push('[');
            out.push_str(&props.join(","));
            out.push(']');
        }
    }
    out
}

/// Applies `properties` on top of `state`, failing when the registry cannot represent them.
fn apply_properties(
    state: u16,
    properties: &BTreeMap<String, String>,
    block: &str,
    regs: &Version26_3Registries,
) -> Result<u16, String> {
    if properties.is_empty() {
        return Ok(state);
    }
    let pairs: Vec<(&str, &str)> = properties
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    regs.state_with_properties(state, &pairs)
        .ok_or_else(|| format!("cannot apply properties {properties:?} to '{block}'"))
}

/// Compares `expected` block states against the world.
fn check_expected(
    scenario_name: &str,
    expected: &[ExpectedBlockState],
    world: &mut WorldState,
    regs: &Version26_3Registries,
) -> Result<(), String> {
    for expected in expected {
        let [x, y, z] = expected.pos;
        let actual_state = world.get_block_in(DimensionId::Overworld, x, y, z);
        let actual_block = regs
            .block_by_state(actual_state)
            .map_or_else(|| format!("state:{actual_state}"), |b| b.name.clone());
        if actual_block != expected.block {
            return Err(format!(
                "scenario '{scenario_name}': at {:?} expected block {} but got {} ({})",
                expected.pos,
                expected.block,
                actual_block,
                describe_state(actual_state, regs)
            ));
        }
        for (property, expected_value) in &expected.properties {
            let actual_value = regs.state_property(actual_state, property);
            if actual_value != Some(expected_value.as_str()) {
                return Err(format!(
                    "scenario '{scenario_name}': at {:?} expected {property}={expected_value} but got {property}={} ({})",
                    expected.pos,
                    actual_value.unwrap_or("<missing>"),
                    describe_state(actual_state, regs)
                ));
            }
        }
    }
    Ok(())
}

/// Replays `scenario` on a fresh world and compares the final states.
///
/// Returns the first mismatch as a human-readable diff.
pub fn run_scenario(
    scenario: &StateScenario,
    regs: &Arc<Version26_3Registries>,
) -> Result<(), String> {
    let mut world = WorldState::new_with_registries(None, Arc::clone(regs));
    let mut sim = WorldSim::default();
    let mut tick = 0_u64;

    for step in &scenario.steps {
        tick += 1;
        match step {
            OracleStep::Place {
                block,
                pos,
                yaw,
                pitch,
                face,
                cursor_y,
                properties,
            } => {
                let raw = regs
                    .block_by_name(block)
                    .ok_or_else(|| format!("unknown block '{block}'"))?
                    .default_state;
                let mut state =
                    orient_block_on_place_with(raw, *yaw, *pitch, *face, *cursor_y, regs);
                let name = regs
                    .block_by_state(state)
                    .map_or_else(String::new, |b| b.name.clone());
                if name.ends_with("_door")
                    && let Some(hinged) = door_hinge_at(
                        &mut world,
                        DimensionId::Overworld,
                        (pos[0], pos[1], pos[2]),
                        state,
                        regs,
                    )
                    .and_then(|hinge| regs.state_with_properties(state, &[("hinge", hinge)]))
                {
                    state = hinged;
                } else if (name == "minecraft:chest" || name == "minecraft:trapped_chest")
                    && let Some(typed) = crate::world::sim::chest_type_for_placement(
                        &mut world,
                        DimensionId::Overworld,
                        pos[0],
                        pos[1],
                        pos[2],
                        state,
                        regs,
                    )
                    .and_then(|kind| regs.state_with_properties(state, &[("type", kind)]))
                {
                    state = typed;
                }
                if name.ends_with("_leaves")
                    && let Some(persistent) =
                        regs.state_with_properties(state, &[("persistent", "true")])
                {
                    state = persistent;
                }
                state = orient_two_block_placement(state, *yaw, regs);
                state = apply_properties(state, properties, block, regs)?;
                let companion = match two_block_companion(
                    &mut world,
                    DimensionId::Overworld,
                    (pos[0], pos[1], pos[2]),
                    state,
                    regs,
                ) {
                    TwoBlockPlacement::Blocked => {
                        return Err(format!(
                            "cannot place '{block}' at {pos:?}: companion position is blocked"
                        ));
                    }
                    TwoBlockPlacement::Companion { pos, state } => Some((pos, state)),
                    TwoBlockPlacement::Single => None,
                };
                if !world.set_block_in(DimensionId::Overworld, pos[0], pos[1], pos[2], state) {
                    return Err(format!("cannot place '{block}' at {pos:?}"));
                }
                if let Some((companion_pos, companion_state)) = companion {
                    if !world.set_block_in(
                        DimensionId::Overworld,
                        companion_pos.0,
                        companion_pos.1,
                        companion_pos.2,
                        companion_state,
                    ) {
                        return Err(format!(
                            "cannot place companion of '{block}' at {companion_pos:?}"
                        ));
                    }
                    sim.on_block_changed_in(
                        &mut world,
                        DimensionId::Overworld,
                        companion_pos.0,
                        companion_pos.1,
                        companion_pos.2,
                        tick,
                    );
                }
                sim.on_block_changed_in(
                    &mut world,
                    DimensionId::Overworld,
                    pos[0],
                    pos[1],
                    pos[2],
                    tick,
                );
            }
            OracleStep::Set {
                block,
                pos,
                properties,
            } => {
                let base = regs
                    .block_by_name(block)
                    .ok_or_else(|| format!("unknown block '{block}'"))?
                    .default_state;
                let state = apply_properties(base, properties, block, regs)?;
                if !world.set_block_in(DimensionId::Overworld, pos[0], pos[1], pos[2], state) {
                    return Err(format!("cannot set '{block}' at {pos:?}"));
                }
                sim.on_block_changed_in(
                    &mut world,
                    DimensionId::Overworld,
                    pos[0],
                    pos[1],
                    pos[2],
                    tick,
                );
            }
            OracleStep::Break { pos } => {
                world.set_block_in(DimensionId::Overworld, pos[0], pos[1], pos[2], 0);
                sim.on_block_changed_in(
                    &mut world,
                    DimensionId::Overworld,
                    pos[0],
                    pos[1],
                    pos[2],
                    tick,
                );
            }
            OracleStep::Tick { ticks } => {
                for _ in 0..*ticks {
                    sim.step(&mut world, tick);
                    tick += 1;
                }
            }
            OracleStep::Check { expected } => {
                check_expected(&scenario.name, expected, &mut world, regs)?;
            }
        }
    }

    check_expected(&scenario.name, &scenario.expected, &mut world, regs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registries::synthetic_26_3_test_provider;
    use rad_core::registry_provider::{
        BlockRegistryEntry, RegistryProvider, RegistryProviderError, RegistryTagSet, TagDefinition,
        VersionMetadata,
    };
    use rad_core::version_package::{BlockPackageDef, BlockPropertyDef};

    fn prop(name: &str, values: &[&str]) -> BlockPropertyDef {
        BlockPropertyDef {
            name: name.to_owned(),
            values: values.iter().map(|value| (*value).to_owned()).collect(),
        }
    }

    fn facing() -> BlockPropertyDef {
        prop("facing", &["north", "south", "west", "east"])
    }

    fn waterlogged() -> BlockPropertyDef {
        prop("waterlogged", &["false", "true"])
    }

    /// Synthetic provider with property schemas for the blocks under test.
    struct GoldenTestProvider {
        blocks: Vec<BlockRegistryEntry>,
        defs: Vec<BlockPackageDef>,
    }

    impl GoldenTestProvider {
        fn new() -> Self {
            let schemas: Vec<(&str, u16, Vec<BlockPropertyDef>)> = vec![
                (
                    "minecraft:chest",
                    24,
                    vec![
                        facing(),
                        prop("type", &["single", "left", "right"]),
                        waterlogged(),
                    ],
                ),
                (
                    "minecraft:oak_stairs",
                    80,
                    vec![
                        facing(),
                        prop("half", &["bottom", "top"]),
                        prop(
                            "shape",
                            &[
                                "straight",
                                "inner_left",
                                "inner_right",
                                "outer_left",
                                "outer_right",
                            ],
                        ),
                        waterlogged(),
                    ],
                ),
                (
                    "minecraft:oak_door",
                    64,
                    vec![
                        facing(),
                        prop("half", &["lower", "upper"]),
                        prop("hinge", &["left", "right"]),
                        prop("open", &["false", "true"]),
                        prop("powered", &["false", "true"]),
                    ],
                ),
                (
                    "minecraft:cobblestone_wall",
                    324,
                    vec![
                        prop("north", &["none", "low", "tall"]),
                        prop("east", &["none", "low", "tall"]),
                        prop("south", &["none", "low", "tall"]),
                        prop("west", &["none", "low", "tall"]),
                        prop("up", &["true", "false"]),
                        waterlogged(),
                    ],
                ),
                (
                    "minecraft:oak_fence",
                    32,
                    vec![
                        prop("north", &["false", "true"]),
                        prop("east", &["false", "true"]),
                        prop("south", &["false", "true"]),
                        prop("west", &["false", "true"]),
                        waterlogged(),
                    ],
                ),
                (
                    "minecraft:glass_pane",
                    32,
                    vec![
                        prop("north", &["false", "true"]),
                        prop("east", &["false", "true"]),
                        prop("south", &["false", "true"]),
                        prop("west", &["false", "true"]),
                        waterlogged(),
                    ],
                ),
                (
                    "minecraft:oak_slab",
                    6,
                    vec![prop("type", &["bottom", "top", "double"]), waterlogged()],
                ),
                (
                    "minecraft:oak_fence_gate",
                    32,
                    vec![
                        facing(),
                        prop("open", &["false", "true"]),
                        prop("powered", &["false", "true"]),
                        prop("in_wall", &["false", "true"]),
                    ],
                ),
                (
                    "minecraft:oak_leaves",
                    28,
                    vec![
                        prop("distance", &["1", "2", "3", "4", "5", "6", "7"]),
                        prop("persistent", &["false", "true"]),
                        waterlogged(),
                    ],
                ),
                (
                    "minecraft:red_bed",
                    16,
                    vec![
                        facing(),
                        prop("part", &["foot", "head"]),
                        prop("occupied", &["false", "true"]),
                    ],
                ),
                (
                    "minecraft:tall_grass",
                    2,
                    vec![prop("half", &["lower", "upper"])],
                ),
                (
                    "minecraft:sunflower",
                    2,
                    vec![prop("half", &["lower", "upper"])],
                ),
                (
                    "minecraft:lilac",
                    2,
                    vec![prop("half", &["lower", "upper"])],
                ),
                ("minecraft:oak_log", 3, vec![prop("axis", &["x", "y", "z"])]),
                (
                    "minecraft:grass_block",
                    2,
                    vec![prop("snowy", &["false", "true"])],
                ),
                ("minecraft:stone", 1, Vec::new()),
                ("minecraft:snow", 1, Vec::new()),
                ("minecraft:dirt", 1, Vec::new()),
            ];

            let base = synthetic_26_3_test_provider();
            let mut blocks = Vec::new();
            let mut next_state = 0u16;
            let mut idx = 0u16;
            while let Some(entry) = base.block_by_state(idx) {
                let count = entry.max_state - entry.min_state + 1;
                if !schemas.iter().any(|(name, _, _)| *name == entry.name) {
                    blocks.push(BlockRegistryEntry {
                        block_id: blocks.len() as u16,
                        name: entry.name.clone(),
                        default_state: next_state,
                        min_state: next_state,
                        max_state: next_state + count - 1,
                    });
                    next_state += count;
                }
                idx = entry.max_state + 1;
            }
            let mut defs = Vec::new();
            for (name, count, properties) in schemas {
                let block = BlockRegistryEntry {
                    block_id: blocks.len() as u16,
                    name: name.to_owned(),
                    default_state: next_state,
                    min_state: next_state,
                    max_state: next_state + count - 1,
                };
                blocks.push(block.clone());
                next_state += count;
                defs.push(BlockPackageDef {
                    block_id: block.block_id,
                    name: name.to_owned(),
                    default_state: block.default_state,
                    min_state: block.min_state,
                    max_state: block.max_state,
                    mining: None,
                    properties,
                });
            }
            Self { blocks, defs }
        }
    }

    impl RegistryProvider for GoldenTestProvider {
        fn metadata(&self) -> VersionMetadata {
            synthetic_26_3_test_provider().metadata()
        }

        fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
            self.blocks.iter().find(|block| block.name == name).cloned()
        }

        fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
            self.blocks
                .iter()
                .find(|block| state >= block.min_state && state <= block.max_state)
                .cloned()
        }

        fn block_properties(&self, block_name: &str) -> Option<&[BlockPropertyDef]> {
            self.defs
                .iter()
                .find(|def| def.name == block_name)
                .map(|def| def.properties.as_slice())
        }

        fn state_property(&self, state: u16, property: &str) -> Option<&str> {
            let block = self.block_by_state(state)?;
            self.defs
                .iter()
                .find(|def| def.name == block.name)?
                .state_property(state, property)
        }

        fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
            let block = self.block_by_state(state)?;
            self.defs
                .iter()
                .find(|def| def.name == block.name)?
                .state_with_properties(state, properties)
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
            Ok(vec![TagDefinition {
                name: "minecraft:supports_vegetation".to_owned(),
                members: vec![
                    "minecraft:dirt".to_owned(),
                    "minecraft:grass_block".to_owned(),
                ],
            }])
        }

        fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            Ok(Vec::new())
        }

        fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
            Ok(Vec::new())
        }
    }

    fn fixtures_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("block_state_oracle")
    }

    #[test]
    fn golden_block_state_fixtures_match() {
        let regs = Arc::new(
            Version26_3Registries::from_provider(Arc::new(GoldenTestProvider::new()), true)
                .expect("golden test registries"),
        );
        let dir = fixtures_dir();
        let entries = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("cannot read fixtures directory {}: {e}", dir.display()));
        let mut ran = 0_usize;
        for entry in entries {
            let path = entry.expect("fixture entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read fixture");
            let scenario = StateScenario::from_json(&bytes)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            run_scenario(&scenario, &regs)
                .unwrap_or_else(|diff| panic!("{}: {diff}", path.display()));
            ran += 1;
        }
        assert!(ran >= 4, "expected at least 4 fixtures, ran {ran}");
    }

    #[test]
    fn runner_reports_property_level_diff() {
        let regs = Arc::new(
            Version26_3Registries::from_provider(Arc::new(GoldenTestProvider::new()), true)
                .expect("golden test registries"),
        );
        let scenario = StateScenario::from_json(
            br#"{
                "name": "intentional_mismatch",
                "steps": [ { "op": "set", "block": "minecraft:oak_slab", "pos": [0, 64, 0] } ],
                "expected": [ { "pos": [0, 64, 0], "block": "minecraft:oak_slab",
                                "properties": { "type": "double" } } ]
            }"#,
        )
        .unwrap();
        let diff = run_scenario(&scenario, &regs).unwrap_err();
        assert!(diff.contains("expected type=double"), "{diff}");
    }
}
