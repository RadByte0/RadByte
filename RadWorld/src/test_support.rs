//! Test-only synthetic registry provider for RadWorld unit tests.
//!
//! Replicates the block table of the version crate synthetic test provider
//! (same names, order, and state ranges) so hard-coded state IDs in the moved
//! Anvil tests keep their meaning. Duplicated under cfg(test) because RadWorld
//! must not depend on the version crate; deduplicate into rad-core later.

use rad_core::registry_provider::{BlockRegistryEntry, RegistryProvider, RegistryProviderError};
use rustc_hash::FxHashMap;

#[derive(Debug)]
#[doc(hidden)]
pub struct Synthetic26_3TestProvider {
    blocks: Vec<BlockRegistryEntry>,
    items: FxHashMap<String, i32>,
    item_names: FxHashMap<i32, String>,
    entities: FxHashMap<String, i32>,
    menus: FxHashMap<String, i32>,
}

impl RegistryProvider for Synthetic26_3TestProvider {
    fn metadata(&self) -> rad_core::registry_provider::VersionMetadata {
        rad_core::registry_provider::VersionMetadata {
            game_version: "26.3".to_owned(),
            protocol_version: 777,
            world_data_version: 4786,
            source: "synthetic-26-3-test".to_owned(),
            is_synthetic_fixture: true,
        }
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

    fn item_by_name(&self, name: &str) -> Option<i32> {
        self.items.get(name).copied()
    }

    fn item_name_by_id(&self, id: i32) -> Option<&str> {
        self.item_names.get(&id).map(String::as_str)
    }

    fn entity_by_name(&self, name: &str) -> Option<i32> {
        self.entities.get(name).copied()
    }

    fn menu_by_name(&self, name: &str) -> Option<i32> {
        self.menus.get(name).copied()
    }

    fn block_tags(
        &self,
    ) -> Result<Vec<rad_core::registry_provider::TagDefinition>, RegistryProviderError> {
        Ok(vec![rad_core::registry_provider::TagDefinition {
            name: "minecraft:mineable/pickaxe".to_owned(),
            members: vec!["minecraft:furnace".to_owned()],
        }])
    }

    fn item_tags(
        &self,
    ) -> Result<Vec<rad_core::registry_provider::TagDefinition>, RegistryProviderError> {
        Ok(vec![rad_core::registry_provider::TagDefinition {
            name: "minecraft:planks".to_owned(),
            members: vec!["minecraft:oak_planks".to_owned()],
        }])
    }

    fn core_registry_tags(
        &self,
    ) -> Result<Vec<rad_core::registry_provider::RegistryTagSet>, RegistryProviderError> {
        Ok(vec![rad_core::registry_provider::RegistryTagSet {
            registry_id: "minecraft:damage_type".to_owned(),
            tags: vec![rad_core::registry_provider::TagDefinition {
                name: "minecraft:is_fire".to_owned(),
                members: vec!["minecraft:in_fire".to_owned()],
            }],
        }])
    }
}

/// Supplies synthetic IDs for tests that exercise the in-process server.
#[doc(hidden)]
pub fn synthetic_26_3_test_provider() -> Synthetic26_3TestProvider {
    let block_names = [
        "minecraft:air",
        "minecraft:bedrock",
        "minecraft:chest",
        "minecraft:crafting_table",
        "minecraft:end_stone",
        "minecraft:fire",
        "minecraft:furnace",
        "minecraft:gravel",
        "minecraft:lever",
        "minecraft:oak_planks",
        "minecraft:redstone_lamp",
        "minecraft:redstone_torch",
        "minecraft:redstone_wire",
        "minecraft:sand",
        "minecraft:tnt",
        "minecraft:water",
        "minecraft:wheat",
    ];
    let mut blocks = Vec::new();
    let mut next_state = 0u16;
    for (idx, name) in block_names.iter().enumerate() {
        let min_state = next_state;
        // Give multi-state blocks (water, lever, redstone_*, wheat) a small range.
        let count = if *name == "minecraft:water"
            || *name == "minecraft:redstone_wire"
            || *name == "minecraft:wheat"
        {
            16
        } else if *name == "minecraft:lever"
            || *name == "minecraft:redstone_lamp"
            || *name == "minecraft:redstone_torch"
        {
            4
        } else {
            1
        };
        let max_state = min_state + count - 1;
        blocks.push(BlockRegistryEntry {
            block_id: idx as u16,
            name: (*name).to_owned(),
            default_state: min_state,
            min_state,
            max_state,
        });
        next_state = max_state + 1;
    }

    let item_names_list = [
        "minecraft:apple",
        "minecraft:arrow",
        "minecraft:bow",
        "minecraft:bread",
        "minecraft:chest",
        "minecraft:coal",
        "minecraft:cooked_porkchop",
        "minecraft:crafting_table",
        "minecraft:furnace",
        "minecraft:oak_log",
        "minecraft:oak_planks",
        "minecraft:redstone",
        "minecraft:snowball",
        "minecraft:stick",
        "minecraft:torch",
        "minecraft:wooden_pickaxe",
        // Appended (indices/IDs of the entries above must stay stable for
        // tests that hardcode early synthetic IDs): survival loot + furnace.
        "minecraft:beef",
        "minecraft:bone",
        "minecraft:chicken",
        "minecraft:cobblestone",
        "minecraft:ender_pearl",
        "minecraft:feather",
        "minecraft:gunpowder",
        "minecraft:iron_ingot",
        "minecraft:leather",
        "minecraft:mutton",
        "minecraft:phantom_membrane",
        "minecraft:poppy",
        "minecraft:porkchop",
        "minecraft:rabbit",
        "minecraft:rabbit_hide",
        "minecraft:raw_iron",
        "minecraft:rotten_flesh",
        "minecraft:string",
        "minecraft:white_wool",
        // Appended (Wave 14-15 Agent 4): boss death drops.
        "minecraft:nether_star",
        "minecraft:dragon_egg",
    ];
    let mut items = FxHashMap::default();
    let mut item_names = FxHashMap::default();
    for (idx, name) in item_names_list.iter().enumerate() {
        let id = idx as i32 + 1;
        items.insert((*name).to_owned(), id);
        item_names.insert(id, (*name).to_owned());
    }

    let mut entities = FxHashMap::default();
    for (idx, name) in [
        "minecraft:arrow",
        "minecraft:item",
        "minecraft:pig",
        "minecraft:player",
        "minecraft:skeleton",
        "minecraft:snowball",
        "minecraft:zombie",
    ]
    .iter()
    .enumerate()
    {
        entities.insert((*name).to_owned(), idx as i32 + 1);
    }

    let mut menus = FxHashMap::default();
    menus.insert("minecraft:crafting".to_owned(), 1);
    menus.insert("minecraft:furnace".to_owned(), 2);

    Synthetic26_3TestProvider {
        blocks,
        items,
        item_names,
        entities,
        menus,
    }
}
