//! Resolved Minecraft 26.3 (`protocol 777`) registries backed by a [`RegistryProvider`].

use std::sync::Arc;

use rad_core::registry_provider::{
    BlockRegistryEntry, LoadedPackageRegistryProvider, RegistryProvider, RegistryProviderError,
    RegistryTagSet, TagDefinition, VersionMetadata,
};
use rad_core::version_package::LoadedVersionPackage;
use rustc_hash::FxHashMap;

/// [`RegistryProvider`] adapter owning an `Arc<LoadedVersionPackage>`.
#[derive(Debug, Clone)]
pub struct ArcPackageRegistryProvider(pub Arc<LoadedVersionPackage>);

impl RegistryProvider for ArcPackageRegistryProvider {
    fn metadata(&self) -> VersionMetadata {
        LoadedPackageRegistryProvider::new(&self.0).metadata()
    }

    fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
        LoadedPackageRegistryProvider::new(&self.0).block_by_name(name)
    }

    fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
        LoadedPackageRegistryProvider::new(&self.0).block_by_state(state)
    }

    fn block_properties(
        &self,
        block_name: &str,
    ) -> Option<&[rad_core::version_package::BlockPropertyDef]> {
        self.0
            .block_by_name(block_name)
            .map(|block| block.properties.as_slice())
    }

    fn state_property(&self, state: u16, property: &str) -> Option<&str> {
        self.0.state_property(state, property)
    }

    fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
        self.0.state_with_properties(state, properties)
    }

    fn item_by_name(&self, name: &str) -> Option<i32> {
        LoadedPackageRegistryProvider::new(&self.0).item_by_name(name)
    }

    fn item_name_by_id(&self, id: i32) -> Option<&str> {
        self.0.item_name_by_id(id)
    }

    fn entity_by_name(&self, name: &str) -> Option<i32> {
        LoadedPackageRegistryProvider::new(&self.0).entity_by_name(name)
    }

    fn menu_by_name(&self, name: &str) -> Option<i32> {
        LoadedPackageRegistryProvider::new(&self.0).menu_by_name(name)
    }

    fn biome_by_name(&self, name: &str) -> Option<i32> {
        self.0.biome_id_by_name(name)
    }

    fn biome_name_by_id(&self, id: i32) -> Option<String> {
        self.0
            .biome_names()
            .and_then(|names| names.get(id as usize).cloned())
    }

    fn biome_names(&self) -> Option<Vec<String>> {
        self.0.biome_names()
    }

    fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
        LoadedPackageRegistryProvider::new(&self.0).block_tags()
    }

    fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
        LoadedPackageRegistryProvider::new(&self.0).item_tags()
    }

    fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
        LoadedPackageRegistryProvider::new(&self.0).core_registry_tags()
    }
}

/// Pre-resolved block registry entries required by the 26.3 runtime.
#[derive(Debug, Clone)]
pub struct BlockIds {
    /// `minecraft:air`
    pub air: BlockRegistryEntry,
    /// Optional `minecraft:cave_air`
    pub cave_air: Option<BlockRegistryEntry>,
    /// Optional `minecraft:void_air`
    pub void_air: Option<BlockRegistryEntry>,
    /// `minecraft:bedrock`
    pub bedrock: BlockRegistryEntry,
    /// `minecraft:chest`
    pub chest: BlockRegistryEntry,
    /// `minecraft:crafting_table`
    pub crafting_table: BlockRegistryEntry,
    /// `minecraft:end_stone`
    pub end_stone: BlockRegistryEntry,
    /// `minecraft:fire`
    pub fire: BlockRegistryEntry,
    /// `minecraft:furnace`
    pub furnace: BlockRegistryEntry,
    /// `minecraft:gravel`
    pub gravel: BlockRegistryEntry,
    /// Optional `minecraft:lava`
    pub lava: Option<BlockRegistryEntry>,
    /// Optional `minecraft:bubble_column`
    pub bubble_column: Option<BlockRegistryEntry>,
    /// `minecraft:lever`
    pub lever: BlockRegistryEntry,
    /// `minecraft:oak_planks`
    pub oak_planks: BlockRegistryEntry,
    /// `minecraft:redstone_lamp`
    pub redstone_lamp: BlockRegistryEntry,
    /// `minecraft:redstone_torch`
    pub redstone_torch: BlockRegistryEntry,
    /// `minecraft:redstone_wire`
    pub redstone_wire: BlockRegistryEntry,
    /// `minecraft:sand`
    pub sand: BlockRegistryEntry,
    /// `minecraft:tnt`
    pub tnt: BlockRegistryEntry,
    /// `minecraft:water`
    pub water: BlockRegistryEntry,
    /// `minecraft:wheat`
    pub wheat: BlockRegistryEntry,
}

/// Pre-resolved item numeric IDs required by the 26.3 runtime.
#[derive(Debug, Clone, Copy)]
pub struct ItemIds {
    /// `minecraft:apple`
    pub apple: i32,
    /// `minecraft:arrow`
    pub arrow: i32,
    /// `minecraft:bow`
    pub bow: i32,
    /// `minecraft:bread`
    pub bread: i32,
    /// `minecraft:chest`
    pub chest: i32,
    /// `minecraft:coal`
    pub coal: i32,
    /// `minecraft:cooked_porkchop`
    pub cooked_porkchop: i32,
    /// `minecraft:crafting_table`
    pub crafting_table: i32,
    /// `minecraft:furnace`
    pub furnace: i32,
    /// `minecraft:oak_log`
    pub oak_log: i32,
    /// `minecraft:oak_planks`
    pub oak_planks: i32,
    /// `minecraft:redstone`
    pub redstone: i32,
    /// `minecraft:snowball`
    pub snowball: i32,
    /// `minecraft:stick`
    pub stick: i32,
    /// `minecraft:torch`
    pub torch: i32,
    /// `minecraft:wooden_pickaxe`
    pub wooden_pickaxe: i32,
}

/// Pre-resolved entity type numeric IDs required by the 26.3 runtime.
#[derive(Debug, Clone, Copy)]
pub struct EntityIds {
    /// `minecraft:arrow`
    pub arrow: i32,
    /// `minecraft:chicken`
    pub chicken: i32,
    /// `minecraft:cow`
    pub cow: i32,
    /// `minecraft:creeper`
    pub creeper: i32,
    /// `minecraft:enderman`
    pub enderman: i32,
    /// `minecraft:cat` (falls back to pig in minimal registries).
    pub cat: i32,
    /// `minecraft:drowned` (falls back to zombie in minimal registries).
    pub drowned: i32,
    /// `minecraft:husk` (falls back to zombie in minimal registries).
    pub husk: i32,
    /// `minecraft:iron_golem`
    pub iron_golem: i32,
    /// `minecraft:item`
    pub item: i32,
    /// `minecraft:phantom`
    pub phantom: i32,
    /// `minecraft:pig`
    pub pig: i32,
    /// `minecraft:player`
    pub player: i32,
    /// `minecraft:rabbit` (falls back to pig in minimal registries).
    pub rabbit: i32,
    /// `minecraft:sheep`
    pub sheep: i32,
    /// `minecraft:skeleton`
    pub skeleton: i32,
    /// `minecraft:snowball`
    pub snowball: i32,
    /// `minecraft:spider`
    pub spider: i32,
    /// `minecraft:villager`
    pub villager: i32,
    /// `minecraft:wolf` (falls back to pig in minimal registries).
    pub wolf: i32,
    /// `minecraft:zombie`
    pub zombie: i32,
}

/// Pre-resolved menu type numeric IDs required by the 26.3 runtime.
#[derive(Debug, Clone, Copy)]
pub struct MenuIds {
    /// `minecraft:crafting`
    pub crafting: i32,
    /// `minecraft:furnace`
    pub furnace: i32,
    /// `minecraft:blast_furnace` (falls back to `furnace` in minimal fixtures)
    pub blast_furnace: i32,
    /// `minecraft:smoker` (falls back to `furnace` in minimal fixtures)
    pub smoker: i32,
}

/// Resolved 26.3 registries backed by a [`RegistryProvider`].
#[derive(Clone)]
pub struct Version26_3Registries {
    provider: Arc<dyn RegistryProvider>,
    /// Resolved block entries.
    pub blocks: BlockIds,
    /// Resolved item IDs.
    pub items: ItemIds,
    /// Resolved entity type IDs.
    pub entities: EntityIds,
    /// Resolved menu type IDs.
    pub menus: MenuIds,
    /// Memoized provider lookups: sim helpers resolve block entries per
    /// neighbour per tick, and the provider path allocates Strings and
    /// clones entries on every call. Entries are cached as
    /// `Arc<BlockRegistryEntry>` (plan 8.7) so the `*_ref` hit path costs
    /// one refcount bump instead of a `String` + struct clone; the legacy
    /// owned-returning API derives its clone from the same cache.
    by_state_cache: Arc<std::sync::RwLock<FxHashMap<u16, Option<Arc<BlockRegistryEntry>>>>>,
    by_name_cache: Arc<std::sync::RwLock<FxHashMap<String, Option<Arc<BlockRegistryEntry>>>>>,
}

impl std::fmt::Debug for Version26_3Registries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Version26_3Registries")
            .field("metadata", &self.provider.metadata())
            .finish()
    }
}

fn require_block(
    provider: &dyn RegistryProvider,
    name: &str,
) -> Result<BlockRegistryEntry, RegistryProviderError> {
    provider
        .block_by_name(name)
        .ok_or_else(|| RegistryProviderError::MissingData(format!("missing block '{name}'")))
}

fn require_item(provider: &dyn RegistryProvider, name: &str) -> Result<i32, RegistryProviderError> {
    provider
        .item_by_name(name)
        .ok_or_else(|| RegistryProviderError::MissingData(format!("missing item '{name}'")))
}

fn require_entity(
    provider: &dyn RegistryProvider,
    name: &str,
) -> Result<i32, RegistryProviderError> {
    provider
        .entity_by_name(name)
        .ok_or_else(|| RegistryProviderError::MissingData(format!("missing entity '{name}'")))
}

fn require_menu(provider: &dyn RegistryProvider, name: &str) -> Result<i32, RegistryProviderError> {
    provider
        .menu_by_name(name)
        .ok_or_else(|| RegistryProviderError::MissingData(format!("missing menu '{name}'")))
}

/// Returns `true` if `state` falls within `entry`'s inclusive state range.
#[inline]
pub fn state_in_entry(entry: &BlockRegistryEntry, state: u16) -> bool {
    state >= entry.min_state && state <= entry.max_state
}

impl Version26_3Registries {
    /// Resolves and validates all required 26.3 registries from `provider`.
    ///
    /// When `allow_synthetic` is `false`, synthetic test fixtures are rejected.
    pub fn from_provider(
        provider: Arc<dyn RegistryProvider>,
        allow_synthetic: bool,
    ) -> Result<Self, RegistryProviderError> {
        provider.validate(!allow_synthetic)?;

        let blocks = BlockIds {
            air: require_block(provider.as_ref(), "minecraft:air")?,
            cave_air: provider.block_by_name("minecraft:cave_air"),
            void_air: provider.block_by_name("minecraft:void_air"),
            bedrock: require_block(provider.as_ref(), "minecraft:bedrock")?,
            chest: require_block(provider.as_ref(), "minecraft:chest")?,
            crafting_table: require_block(provider.as_ref(), "minecraft:crafting_table")?,
            end_stone: require_block(provider.as_ref(), "minecraft:end_stone")?,
            fire: require_block(provider.as_ref(), "minecraft:fire")?,
            furnace: require_block(provider.as_ref(), "minecraft:furnace")?,
            gravel: require_block(provider.as_ref(), "minecraft:gravel")?,
            lava: provider.block_by_name("minecraft:lava"),
            bubble_column: provider.block_by_name("minecraft:bubble_column"),
            lever: require_block(provider.as_ref(), "minecraft:lever")?,
            oak_planks: require_block(provider.as_ref(), "minecraft:oak_planks")?,
            redstone_lamp: require_block(provider.as_ref(), "minecraft:redstone_lamp")?,
            redstone_torch: require_block(provider.as_ref(), "minecraft:redstone_torch")?,
            redstone_wire: require_block(provider.as_ref(), "minecraft:redstone_wire")?,
            sand: require_block(provider.as_ref(), "minecraft:sand")?,
            tnt: require_block(provider.as_ref(), "minecraft:tnt")?,
            water: require_block(provider.as_ref(), "minecraft:water")?,
            wheat: require_block(provider.as_ref(), "minecraft:wheat")?,
        };

        let items = ItemIds {
            apple: require_item(provider.as_ref(), "minecraft:apple")?,
            arrow: require_item(provider.as_ref(), "minecraft:arrow")?,
            bow: require_item(provider.as_ref(), "minecraft:bow")?,
            bread: require_item(provider.as_ref(), "minecraft:bread")?,
            chest: require_item(provider.as_ref(), "minecraft:chest")?,
            coal: require_item(provider.as_ref(), "minecraft:coal")?,
            cooked_porkchop: require_item(provider.as_ref(), "minecraft:cooked_porkchop")?,
            crafting_table: require_item(provider.as_ref(), "minecraft:crafting_table")?,
            furnace: require_item(provider.as_ref(), "minecraft:furnace")?,
            oak_log: require_item(provider.as_ref(), "minecraft:oak_log")?,
            oak_planks: require_item(provider.as_ref(), "minecraft:oak_planks")?,
            redstone: require_item(provider.as_ref(), "minecraft:redstone")?,
            snowball: require_item(provider.as_ref(), "minecraft:snowball")?,
            stick: require_item(provider.as_ref(), "minecraft:stick")?,
            torch: require_item(provider.as_ref(), "minecraft:torch")?,
            wooden_pickaxe: require_item(provider.as_ref(), "minecraft:wooden_pickaxe")?,
        };

        let pig = require_entity(provider.as_ref(), "minecraft:pig")?;
        let zombie = require_entity(provider.as_ref(), "minecraft:zombie")?;
        let entities = EntityIds {
            arrow: require_entity(provider.as_ref(), "minecraft:arrow")?,
            cat: provider.entity_by_name("minecraft:cat").unwrap_or(pig),
            chicken: provider.entity_by_name("minecraft:chicken").unwrap_or(pig),
            cow: provider.entity_by_name("minecraft:cow").unwrap_or(pig),
            creeper: provider
                .entity_by_name("minecraft:creeper")
                .unwrap_or(zombie),
            enderman: provider
                .entity_by_name("minecraft:enderman")
                .unwrap_or(zombie),
            drowned: provider
                .entity_by_name("minecraft:drowned")
                .unwrap_or(zombie),
            husk: provider.entity_by_name("minecraft:husk").unwrap_or(zombie),
            iron_golem: provider
                .entity_by_name("minecraft:iron_golem")
                .unwrap_or(pig),
            phantom: provider
                .entity_by_name("minecraft:phantom")
                .unwrap_or(zombie),
            item: require_entity(provider.as_ref(), "minecraft:item")?,
            pig,
            player: require_entity(provider.as_ref(), "minecraft:player")?,
            rabbit: provider.entity_by_name("minecraft:rabbit").unwrap_or(pig),
            sheep: provider.entity_by_name("minecraft:sheep").unwrap_or(pig),
            skeleton: require_entity(provider.as_ref(), "minecraft:skeleton")?,
            snowball: require_entity(provider.as_ref(), "minecraft:snowball")?,
            spider: provider
                .entity_by_name("minecraft:spider")
                .unwrap_or(zombie),
            villager: provider.entity_by_name("minecraft:villager").unwrap_or(pig),
            wolf: provider.entity_by_name("minecraft:wolf").unwrap_or(pig),
            zombie,
        };

        let furnace_menu = require_menu(provider.as_ref(), "minecraft:furnace")?;
        let menus = MenuIds {
            crafting: require_menu(provider.as_ref(), "minecraft:crafting")?,
            furnace: furnace_menu,
            blast_furnace: provider
                .menu_by_name("minecraft:blast_furnace")
                .unwrap_or(furnace_menu),
            smoker: provider
                .menu_by_name("minecraft:smoker")
                .unwrap_or(furnace_menu),
        };

        Ok(Self {
            provider,
            blocks,
            items,
            entities,
            menus,
            by_state_cache: Arc::new(std::sync::RwLock::new(FxHashMap::default())),
            by_name_cache: Arc::new(std::sync::RwLock::new(FxHashMap::default())),
        })
    }

    /// Returns the underlying [`RegistryProvider`].
    pub fn provider(&self) -> &Arc<dyn RegistryProvider> {
        &self.provider
    }

    /// Returns `true` if `state` represents air (`air`, `cave_air`, or `void_air`).
    #[inline]
    pub fn is_air_state(&self, state: u16) -> bool {
        state_in_entry(&self.blocks.air, state)
            || self
                .blocks
                .cave_air
                .as_ref()
                .is_some_and(|e| state_in_entry(e, state))
            || self
                .blocks
                .void_air
                .as_ref()
                .is_some_and(|e| state_in_entry(e, state))
    }

    /// Returns `true` if `state` represents a fluid (`water`, `lava`, or `bubble_column`).
    #[inline]
    pub fn is_fluid_state(&self, state: u16) -> bool {
        state_in_entry(&self.blocks.water, state)
            || self
                .blocks
                .lava
                .as_ref()
                .is_some_and(|e| state_in_entry(e, state))
            || self
                .blocks
                .bubble_column
                .as_ref()
                .is_some_and(|e| state_in_entry(e, state))
    }

    /// Looks up a block entry by resource name (memoized, shared).
    ///
    /// Cache hits clone only the `Arc` (refcount bump), never the entry's
    /// `String` (plan 8.7).
    pub fn block_by_name_ref(&self, name: &str) -> Option<Arc<BlockRegistryEntry>> {
        if let Ok(cache) = self.by_name_cache.read()
            && let Some(entry) = cache.get(name)
        {
            return entry.clone();
        }
        let entry = self.provider.block_by_name(name).map(Arc::new);
        if let Ok(mut cache) = self.by_name_cache.write() {
            cache.insert(name.to_owned(), entry.clone());
        }
        entry
    }

    /// Looks up a block entry by resource name (memoized).
    ///
    /// Kept for callers outside this module that consume an owned entry;
    /// new callers should prefer [`Self::block_by_name_ref`].
    pub fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
        self.block_by_name_ref(name).map(|entry| (*entry).clone())
    }

    /// Looks up a block entry by global block state ID (memoized, shared).
    ///
    /// Cache hits clone only the `Arc` (refcount bump), never the entry's
    /// `String` (plan 8.7).
    pub fn block_by_state_ref(&self, state: u16) -> Option<Arc<BlockRegistryEntry>> {
        if let Ok(cache) = self.by_state_cache.read()
            && let Some(entry) = cache.get(&state)
        {
            return entry.clone();
        }
        let entry = self.provider.block_by_state(state).map(Arc::new);
        if let Ok(mut cache) = self.by_state_cache.write() {
            cache.insert(state, entry.clone());
        }
        entry
    }

    /// Looks up a block entry by global block state ID (memoized).
    ///
    /// Kept for callers outside this module that consume an owned entry
    /// (simulation, common shapes, …); new callers should prefer
    /// [`Self::block_by_state_ref`].
    pub fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
        self.block_by_state_ref(state).map(|entry| (*entry).clone())
    }

    /// Returns the property table of a block, when the version package provides it.
    pub fn block_properties(
        &self,
        name: &str,
    ) -> Option<&[rad_core::version_package::BlockPropertyDef]> {
        self.provider.block_properties(name)
    }

    /// Returns the value of `property` for a block state.
    pub fn state_property(&self, state: u16, property: &str) -> Option<&str> {
        self.provider.state_property(state, property)
    }

    /// Returns `state` with every recognised `(property, value)` pair applied.
    pub fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
        self.provider.state_with_properties(state, properties)
    }

    /// Looks up an item ID by resource name.
    pub fn item_by_name(&self, name: &str) -> Option<i32> {
        self.provider.item_by_name(name)
    }

    /// Looks up an item resource name by numeric ID.
    pub fn item_name_by_id(&self, id: i32) -> Option<&str> {
        self.provider.item_name_by_id(id)
    }
}

/// `crate::world_core::worldgen::WorldgenRegistry` adapter (Wave 19): lets the
/// version-independent worldgen/oracle code query this crate's pre-resolved
/// registry through the trait instead of the concrete type. The range logic
/// mirrors the inherent `is_air_state`/`is_fluid_state` wrappers exactly.
impl crate::world_core::worldgen::WorldgenRegistry for Version26_3Registries {
    fn provider(&self) -> &dyn RegistryProvider {
        self.provider().as_ref()
    }

    fn is_air_state(&self, state: u16) -> bool {
        state_in_entry(&self.blocks.air, state)
            || self
                .blocks
                .cave_air
                .as_ref()
                .is_some_and(|e| state_in_entry(e, state))
            || self
                .blocks
                .void_air
                .as_ref()
                .is_some_and(|e| state_in_entry(e, state))
    }

    fn is_fluid_state(&self, state: u16) -> bool {
        state_in_entry(&self.blocks.water, state)
            || self
                .blocks
                .lava
                .as_ref()
                .is_some_and(|e| state_in_entry(e, state))
            || self
                .blocks
                .bubble_column
                .as_ref()
                .is_some_and(|e| state_in_entry(e, state))
    }

    fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
        self.block_by_state(state)
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use rad_core::registry_provider::{
        RegistryTagSet, SyntheticFixtureRegistryProvider, TagDefinition, VersionMetadata,
    };

    #[derive(Debug)]
    struct EmptyProvider;

    impl RegistryProvider for EmptyProvider {
        fn metadata(&self) -> VersionMetadata {
            VersionMetadata {
                game_version: "26.3".to_string(),
                protocol_version: 777,
                world_data_version: 4786,
                source: "empty-test".to_string(),
                is_synthetic_fixture: false,
            }
        }

        fn block_by_name(&self, _name: &str) -> Option<BlockRegistryEntry> {
            None
        }

        fn block_by_state(&self, _state: u16) -> Option<BlockRegistryEntry> {
            None
        }

        fn item_by_name(&self, _name: &str) -> Option<i32> {
            None
        }

        fn item_name_by_id(&self, _id: i32) -> Option<&str> {
            None
        }

        fn entity_by_name(&self, _name: &str) -> Option<i32> {
            None
        }

        fn menu_by_name(&self, _name: &str) -> Option<i32> {
            None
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

    #[allow(dead_code)]
    pub fn load_minimal_synthetic_fixture_when_allowed() {
        let regs =
            Version26_3Registries::from_provider(Arc::new(synthetic_26_3_test_provider()), true)
                .expect("synthetic fixture should resolve required 26.3 entries");
        assert!(regs.is_air_state(regs.blocks.air.default_state));
        assert!(regs.is_fluid_state(regs.blocks.water.default_state));
        assert!(!regs.is_air_state(regs.blocks.bedrock.default_state));
    }

    #[test]
    fn rejects_synthetic_when_real_data_required() {
        let err = Version26_3Registries::from_provider(
            Arc::new(SyntheticFixtureRegistryProvider::minimal_valid()),
            false,
        )
        .unwrap_err();
        assert!(matches!(err, RegistryProviderError::MissingData(_)));
    }

    #[test]
    fn rejects_missing_entries_on_empty_provider() {
        let err = Version26_3Registries::from_provider(Arc::new(EmptyProvider), true).unwrap_err();
        assert!(matches!(err, RegistryProviderError::MissingData(_)));
    }
}
