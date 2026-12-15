//! End-to-end Vanilla/Paper 26.3 world roundtrip test (Wave 13 Agent 2).
//!
//! Builds a small world in memory, saves it to a temporary directory in the
//! vanilla on-disk layouts (`level.dat`, `region/*.mca`, `DIM-1/region`,
//! `DIM1/region`, `entities/*.mca`, `players/data/<uuid>.dat`), then loads it
//! back into fresh state and asserts block-by-block equality plus the
//! level/player/entity fields. Deterministic: no wall-clock assertions, the
//! only time use is minting a unique temp directory name.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::BytesMut;
use flate2::read::{GzDecoder, ZlibDecoder};
use flate2::write::GzEncoder;
use rad_core::nbt::{NbtTag, decode_named_nbt, encode_named_nbt};
use rad_core::registry_provider::{
    BlockRegistryEntry, RegistryProvider, RegistryTagSet, TagDefinition, VersionMetadata,
};
use rad_core::version_package::BlockPropertyDef;
use rad_version_26_3::gameplay::entity::{
    DroppedItemEntity, EntityManager, MobKind, load_entities_from_world_mca,
    write_entities_to_world_mca,
};
use rad_version_26_3::net::{SavedPlayerData, SavedSlot};
use rad_version_26_3::registries::{Version26_3Registries, synthetic_26_3_test_provider};
use rad_version_26_3::world::anvil::{AnvilRegion, ChunkColumn, VanillaChunkLight};
use rad_version_26_3::world::gamerules::GameRules;
use rad_version_26_3::world::migrate::{read_level_dat_data, write_level_dat_preserving_unknown};
use rad_version_26_3::world::worldgen::DimensionId;
use rad_version_26_3::world::{LevelMetadata, OVERWORLD_SECTIONS, dimension_dir_for};
use uuid::Uuid;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "rad_anvil_roundtrip_{label}_{}_{seq}_{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp world dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn prop(name: &str, values: &[&str]) -> BlockPropertyDef {
    BlockPropertyDef {
        name: name.to_owned(),
        values: values.iter().map(|v| (*v).to_owned()).collect(),
    }
}

/// Test-local registry provider carrying a real property table (mixed-radix
/// layout, last property fastest) so the generic provider-driven mapping is
/// exercised end to end, not just the legacy fallback arithmetic.
struct PropertyProvider {
    blocks: Vec<(BlockRegistryEntry, Vec<BlockPropertyDef>)>,
    biomes: Vec<String>,
}

impl PropertyProvider {
    fn new() -> Self {
        let plain = [
            ("minecraft:air", 0u16, 0u16, 0u16),
            ("minecraft:bedrock", 1, 1, 1),
        ];
        let mut blocks: Vec<(BlockRegistryEntry, Vec<BlockPropertyDef>)> = plain
            .iter()
            .map(|&(name, default_state, min_state, max_state)| {
                let entry = BlockRegistryEntry {
                    block_id: min_state,
                    name: name.to_owned(),
                    default_state,
                    min_state,
                    max_state,
                };
                (entry, Vec::new())
            })
            .collect();
        let mut add =
            |name: &str, min_state: u16, default_state: u16, properties: Vec<BlockPropertyDef>| {
                let count: u32 = properties.iter().map(|p| p.values.len() as u32).product();
                blocks.push((
                    BlockRegistryEntry {
                        block_id: min_state,
                        name: name.to_owned(),
                        default_state,
                        min_state,
                        max_state: min_state + (count as u16) - 1,
                    },
                    properties,
                ));
            };
        let directions = ["north", "south", "west", "east"];
        let ages: Vec<String> = (0..=7).map(|a| a.to_string()).collect();
        let levels: Vec<String> = (0..=15).map(|l| l.to_string()).collect();
        add(
            "minecraft:oak_stairs",
            2,
            2,
            vec![
                prop("facing", &directions),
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
            ],
        );
        add(
            "minecraft:oak_door",
            42,
            42,
            vec![
                prop("facing", &directions),
                prop("half", &["lower", "upper"]),
                prop("hinge", &["left", "right"]),
                prop("open", &["false", "true"]),
            ],
        );
        add(
            "minecraft:wheat",
            74,
            74,
            vec![BlockPropertyDef {
                name: "age".to_owned(),
                values: ages,
            }],
        );
        add("minecraft:chest", 82, 82, vec![prop("facing", &directions)]);
        add(
            "minecraft:water",
            87,
            87,
            vec![BlockPropertyDef {
                name: "level".to_owned(),
                values: levels,
            }],
        );
        add(
            "minecraft:lever",
            103,
            103,
            vec![
                prop("facing", &directions),
                prop("face", &["floor", "wall", "ceiling"]),
                prop("powered", &["false", "true"]),
            ],
        );
        add("minecraft:fire", 127, 127, Vec::new());
        Self {
            blocks,
            biomes: vec![
                "minecraft:plains".to_owned(),
                "minecraft:desert".to_owned(),
                "minecraft:ocean".to_owned(),
            ],
        }
    }

    fn entry(&self, state: u16) -> Option<&(BlockRegistryEntry, Vec<BlockPropertyDef>)> {
        self.blocks
            .iter()
            .find(|(def, _)| state >= def.min_state && state <= def.max_state)
    }

    fn state(&self, block: &str, properties: &[(&str, &str)]) -> u16 {
        let def = self
            .blocks
            .iter()
            .find(|(entry, _)| entry.name == block)
            .expect("test block exists")
            .0
            .clone();
        self.state_with_properties(def.default_state, properties)
            .unwrap_or_else(|| panic!("properties {properties:?} must resolve for {block}"))
    }
}

impl RegistryProvider for PropertyProvider {
    fn metadata(&self) -> VersionMetadata {
        VersionMetadata {
            game_version: "26.3".to_owned(),
            protocol_version: 777,
            world_data_version: 5023,
            source: "anvil-roundtrip-e2e".to_owned(),
            is_synthetic_fixture: true,
        }
    }

    fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
        self.blocks
            .iter()
            .find(|(entry, _)| entry.name == name)
            .map(|(entry, _)| entry.clone())
    }

    fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
        self.entry(state).map(|(entry, _)| entry.clone())
    }

    fn block_properties(&self, block_name: &str) -> Option<&[BlockPropertyDef]> {
        self.blocks
            .iter()
            .find(|(entry, _)| entry.name == block_name)
            .map(|(_, properties)| properties.as_slice())
    }

    fn state_property(&self, state: u16, property: &str) -> Option<&str> {
        let (def, properties) = self.entry(state)?;
        let offset = u32::from(state - def.min_state);
        for (index, def_prop) in properties.iter().enumerate() {
            if def_prop.name != property {
                continue;
            }
            let stride: u32 = properties[index + 1..]
                .iter()
                .map(|p| p.values.len() as u32)
                .product();
            let digit = (offset / stride) as usize % def_prop.values.len();
            return def_prop.values.get(digit).map(String::as_str);
        }
        None
    }

    fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
        let (def, declared) = self.entry(state)?;
        if declared.is_empty() {
            return None;
        }
        let def = def.clone();
        let mut offset = u32::from(state - def.min_state);
        for (name, value) in properties {
            let index = declared.iter().position(|p| p.name == *name)?;
            let declared_prop = &declared[index];
            let new_digit = declared_prop.values.iter().position(|v| v == value)? as u32;
            let stride: u32 = declared[index + 1..]
                .iter()
                .map(|p| p.values.len() as u32)
                .product();
            let old_digit = (offset / stride) % declared_prop.values.len() as u32;
            offset = offset - old_digit * stride + new_digit * stride;
        }
        def.min_state.checked_add(u16::try_from(offset).ok()?)
    }

    fn item_by_name(&self, name: &str) -> Option<i32> {
        match name {
            "minecraft:stick" => Some(1),
            "minecraft:cobblestone" => Some(2),
            _ => None,
        }
    }

    fn item_name_by_id(&self, id: i32) -> Option<&str> {
        match id {
            1 => Some("minecraft:stick"),
            2 => Some("minecraft:cobblestone"),
            _ => None,
        }
    }

    fn entity_by_name(&self, _name: &str) -> Option<i32> {
        None
    }

    fn menu_by_name(&self, _name: &str) -> Option<i32> {
        None
    }

    fn biome_by_name(&self, name: &str) -> Option<i32> {
        self.biomes.iter().position(|b| b == name).map(|i| i as i32)
    }

    fn biome_name_by_id(&self, id: i32) -> Option<String> {
        usize::try_from(id)
            .ok()
            .and_then(|i| self.biomes.get(i).cloned())
    }

    fn block_tags(
        &self,
    ) -> Result<Vec<TagDefinition>, rad_core::registry_provider::RegistryProviderError> {
        Ok(Vec::new())
    }

    fn item_tags(
        &self,
    ) -> Result<Vec<TagDefinition>, rad_core::registry_provider::RegistryProviderError> {
        Ok(Vec::new())
    }

    fn core_registry_tags(
        &self,
    ) -> Result<Vec<RegistryTagSet>, rad_core::registry_provider::RegistryProviderError> {
        Ok(Vec::new())
    }
}

fn decompress_zlib(payload: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    ZlibDecoder::new(payload)
        .read_to_end(&mut raw)
        .expect("stored payload must zlib-decode");
    raw
}

fn decode_root(raw: &[u8]) -> BTreeMap<String, NbtTag> {
    let mut cursor = raw;
    match decode_named_nbt(&mut cursor).expect("stored payload must be named NBT") {
        (_, NbtTag::Compound(root)) => root,
        _ => panic!("chunk root must be a compound"),
    }
}

fn heightmap_value(longs: &[i64], x: usize, z: usize) -> u64 {
    let col = z * 16 + x;
    ((longs[col / 7] as u64) >> ((col % 7) * 9)) & 0x1FF
}

#[test]
fn anvil_world_roundtrip_preserves_blocks_light_heightmaps_and_dimensions() {
    let world_dir = TempDir::new("world");
    let provider = PropertyProvider::new();

    // --- Build the overworld chunk in memory -------------------------------
    let bedrock = provider
        .block_by_name("minecraft:bedrock")
        .unwrap()
        .default_state;
    let stairs_state = provider.state(
        "minecraft:oak_stairs",
        &[
            ("facing", "east"),
            ("half", "top"),
            ("shape", "inner_right"),
        ],
    );
    let door_lower = provider.state(
        "minecraft:oak_door",
        &[
            ("facing", "south"),
            ("half", "lower"),
            ("hinge", "right"),
            ("open", "true"),
        ],
    );
    let door_upper = provider.state(
        "minecraft:oak_door",
        &[
            ("facing", "south"),
            ("half", "upper"),
            ("hinge", "right"),
            ("open", "true"),
        ],
    );
    let wheat_state = provider.state("minecraft:wheat", &[("age", "5")]);
    let chest_state = provider.state("minecraft:chest", &[("facing", "west")]);
    let water_state = provider.state("minecraft:water", &[("level", "3")]);
    let lever_state = provider.state(
        "minecraft:lever",
        &[("facing", "east"), ("face", "floor"), ("powered", "true")],
    );
    let fire_state = provider
        .block_by_name("minecraft:fire")
        .unwrap()
        .default_state;

    let mut column = ChunkColumn::flat();
    // Varied terrain column for heightmap checks: stack up to y=70 at (10, 0).
    for y in 64..=70 {
        assert!(column.set_block(10, y, 0, bedrock));
    }
    assert!(column.set_block(2, 64, 2, stairs_state));
    assert!(column.set_block(3, 64, 3, door_lower));
    assert!(column.set_block(3, 65, 3, door_upper));
    assert!(column.set_block(4, 64, 4, wheat_state));
    assert!(column.set_block(5, 64, 5, chest_state));
    assert!(column.set_block(6, 64, 6, fire_state));
    assert!(column.set_block(7, 64, 7, water_state));
    assert!(column.set_block(8, 64, 8, lever_state));
    column.set_biome_column(1, 1, 1);

    // Block entity (chest with contents) must survive opaque.
    let mut be = BTreeMap::new();
    be.insert("id".into(), NbtTag::String("minecraft:chest".into()));
    be.insert("x".into(), NbtTag::Int(5));
    be.insert("y".into(), NbtTag::Int(64));
    be.insert("z".into(), NbtTag::Int(5));
    let mut slot = BTreeMap::new();
    slot.insert("Slot".into(), NbtTag::Byte(0));
    slot.insert("id".into(), NbtTag::String("minecraft:stick".into()));
    slot.insert("count".into(), NbtTag::Int(3));
    be.insert("Items".into(), NbtTag::List(vec![NbtTag::Compound(slot)]));
    column.block_entities.push(be.clone());

    let mut tick = BTreeMap::new();
    tick.insert("x".into(), NbtTag::Int(7));
    tick.insert("y".into(), NbtTag::Int(64));
    tick.insert("z".into(), NbtTag::Int(7));
    tick.insert("t".into(), NbtTag::Int(12));
    tick.insert("p".into(), NbtTag::Int(0));
    tick.insert("s".into(), NbtTag::String("minecraft:water".into()));
    column.block_ticks.push(tick.clone());

    // Stored light (the current `vanilla_light` store) with distinctive
    // patterns the export must carry verbatim and mark `isLightOn`.
    let mut sky_sections = vec![[0u8; 2048]; OVERWORLD_SECTIONS + 2];
    sky_sections[OVERWORLD_SECTIONS + 1].fill(0xFF);
    sky_sections[9].fill(0xAB);
    let mut block_sections = vec![[0u8; 2048]; OVERWORLD_SECTIONS + 2];
    block_sections[9].fill(0x12);
    column.vanilla_light = Some(Box::new(VanillaChunkLight {
        sky_sections: sky_sections.clone(),
        block_sections: block_sections.clone(),
    }));
    column.dirty = true;

    // --- Save overworld chunk via the production payload path --------------
    let payload = column
        .export_to_vanilla_storage_bytes_with(None, 0, 0, &provider)
        .expect("overworld export must succeed");
    AnvilRegion::write_chunk_payload(world_dir.path(), 0, 0, &payload).unwrap();
    assert!(world_dir.path().join("region/r.0.0.mca").exists());

    // --- Save a Nether chunk into DIM-1/ and an End chunk into DIM1/ -------
    let mut nether = ChunkColumn::flat();
    assert!(nether.set_block(1, 10, 1, stairs_state));
    assert!(nether.set_block(2, 10, 2, bedrock));
    let nether_payload = nether
        .export_to_vanilla_storage_bytes_for_dimension(None, 0, 0, &provider, DimensionId::Nether)
        .expect("nether export must succeed");
    let nether_dir = dimension_dir_for(world_dir.path(), DimensionId::Nether);
    AnvilRegion::write_subdir_chunk_payload(&nether_dir, "region", 0, 0, &nether_payload).unwrap();
    assert!(
        world_dir.path().join("DIM-1/region/r.0.0.mca").exists(),
        "nether chunk must land in DIM-1/region"
    );

    let mut end = ChunkColumn::flat();
    assert!(end.set_block(3, 50, 3, bedrock));
    let end_payload = end
        .export_to_vanilla_storage_bytes_for_dimension(None, 0, 0, &provider, DimensionId::End)
        .expect("end export must succeed");
    let end_dir = dimension_dir_for(world_dir.path(), DimensionId::End);
    AnvilRegion::write_subdir_chunk_payload(&end_dir, "region", 0, 0, &end_payload).unwrap();
    assert!(
        world_dir.path().join("DIM1/region/r.0.0.mca").exists(),
        "end chunk must land in DIM1/region"
    );

    // --- Load into fresh state and compare block by block ------------------
    let stored = AnvilRegion::read_chunk_payload_checked(world_dir.path(), 0, 0)
        .unwrap()
        .expect("overworld chunk present");
    let raw_nbt = decompress_zlib(&stored);
    let root = decode_root(&raw_nbt);
    assert_eq!(root.get("DataVersion"), Some(&NbtTag::Int(5023)));
    assert_eq!(root.get("yPos"), Some(&NbtTag::Int(-4)));
    assert_eq!(root.get("isLightOn"), Some(&NbtTag::Byte(1)));

    let NbtTag::Compound(heightmaps) = root.get("Heightmaps").expect("heightmaps written") else {
        panic!("Heightmaps must be a compound");
    };
    let NbtTag::LongArray(mb) = heightmaps
        .get("MOTION_BLOCKING")
        .expect("MOTION_BLOCKING written")
    else {
        panic!("MOTION_BLOCKING must be a long array");
    };
    assert_eq!(mb.len(), 37);
    // (10, 0) tops out at y=70 -> 70 - (-64) + 1 = 135; (0, 0) tops at the
    // flat bedrock surface y=63 -> 128.
    assert_eq!(heightmap_value(mb, 10, 0), 135);
    assert_eq!(heightmap_value(mb, 0, 0), 128);

    let NbtTag::List(sections) = root.get("sections").expect("sections written") else {
        panic!("sections must be a list");
    };
    for section in sections {
        let NbtTag::Compound(sec) = section else {
            panic!("section must be a compound");
        };
        for key in ["SkyLight", "BlockLight"] {
            match sec.get(key) {
                Some(NbtTag::ByteArray(arr)) => {
                    assert_eq!(arr.len(), 2048, "{key} must be 2048 bytes in every section");
                }
                other => panic!("section missing {key}: {other:?}"),
            }
        }
        if sec.get("Y") == Some(&NbtTag::Byte(4)) {
            assert_eq!(
                sec.get("SkyLight"),
                Some(&NbtTag::ByteArray(
                    sky_sections[9].iter().map(|&b| b as i8).collect()
                ))
            );
            assert_eq!(
                sec.get("BlockLight"),
                Some(&NbtTag::ByteArray(
                    block_sections[9].iter().map(|&b| b as i8).collect()
                ))
            );
        }
    }

    let decoded = ChunkColumn::decode_storage_bytes_checked_with(&stored, &provider)
        .expect("saved chunk must decode in fresh state");
    for y in -64..320 {
        for z in 0..16 {
            for x in 0..16 {
                assert_eq!(
                    decoded.get_block(x, y, z),
                    column.get_block(x, y, z),
                    "block mismatch at ({x}, {y}, {z})"
                );
            }
        }
    }
    assert_eq!(decoded.get_biome(1, 64, 1), 1);
    assert_eq!(decoded.block_entities, vec![be]);
    assert_eq!(decoded.block_ticks, vec![tick]);
    let decoded_light = decoded
        .vanilla_light
        .as_ref()
        .expect("stored light roundtrips");
    assert_eq!(decoded_light.sky_sections[9], sky_sections[9]);
    assert_eq!(decoded_light.block_sections[9], block_sections[9]);

    // Re-export is stable: decoding the second export yields the same chunk.
    let second_raw = decoded
        .export_to_vanilla_nbt_with(None, 0, 0, &provider)
        .expect("second export must succeed");
    let second =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&second_raw, &provider)
            .expect("second export must decode");
    assert!(second.unmapped_properties.is_empty());
    assert_eq!(second.column.get_block(2, 64, 2), stairs_state);
    assert_eq!(second.column.get_block(3, 65, 3), door_upper);
    assert_eq!(second.column.get_block(8, 64, 8), lever_state);

    // Nether/End payloads decode from their dimension folders.
    let nether_stored = AnvilRegion::read_subdir_chunk_payload_checked(&nether_dir, "region", 0, 0)
        .unwrap()
        .expect("nether payload present");
    let nether_root = decode_root(&decompress_zlib(&nether_stored));
    assert_eq!(nether_root.get("yPos"), Some(&NbtTag::Int(0)));
    let nether_decoded =
        ChunkColumn::decode_storage_bytes_checked_with(&nether_stored, &provider).unwrap();
    assert_eq!(nether_decoded.get_block(1, 10, 1), stairs_state);
    assert_eq!(nether_decoded.get_block(2, 10, 2), bedrock);

    let end_stored = AnvilRegion::read_subdir_chunk_payload_checked(&end_dir, "region", 0, 0)
        .unwrap()
        .expect("end payload present");
    let end_decoded =
        ChunkColumn::decode_storage_bytes_checked_with(&end_stored, &provider).unwrap();
    assert_eq!(end_decoded.get_block(3, 50, 3), bedrock);

    // --- Unmapped properties are reported, never panicked/dropped silently -
    let mut props = BTreeMap::new();
    props.insert("facing".into(), NbtTag::String("bogus".into()));
    props.insert("half".into(), NbtTag::String("top".into()));
    let mut palette_entry = BTreeMap::new();
    palette_entry.insert("Name".into(), NbtTag::String("minecraft:oak_stairs".into()));
    palette_entry.insert("Properties".into(), NbtTag::Compound(props));
    let mut bs = BTreeMap::new();
    bs.insert(
        "palette".into(),
        NbtTag::List(vec![NbtTag::Compound(palette_entry)]),
    );
    let mut sec4 = BTreeMap::new();
    sec4.insert("Y".into(), NbtTag::Byte(4));
    sec4.insert("block_states".into(), NbtTag::Compound(bs));
    let mut bad_root = BTreeMap::new();
    bad_root.insert(
        "sections".into(),
        NbtTag::List(vec![NbtTag::Compound(sec4)]),
    );
    let mut bad_buf = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(bad_root), &mut bad_buf).unwrap();
    let imported =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&bad_buf, &provider)
            .expect("known block with one bad property must still import");
    assert_eq!(
        imported.unmapped_properties,
        vec!["minecraft:oak_stairs[facing=bogus]".to_owned()]
    );
    // The recognised half=top property still applied; facing fell back.
    let expected = provider.state("minecraft:oak_stairs", &[("half", "top")]);
    assert_eq!(imported.column.get_block(0, 64, 0), expected);

    // Malformed payloads fail cleanly.
    assert!(ChunkColumn::decode_storage_bytes_checked_with(b"garbage", &provider).is_err());
    assert!(
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&[0x0A, 0x00], &provider)
            .is_err()
    );

    // --- level.dat: known fields + unknown-tag preservation ----------------
    let mut data = BTreeMap::new();
    data.insert("LevelName".into(), NbtTag::String("roundtrip-world".into()));
    data.insert("RandomSeed".into(), NbtTag::Long(42_424_242));
    data.insert("Time".into(), NbtTag::Long(1000));
    data.insert("DayTime".into(), NbtTag::Long(6000));
    data.insert("SpawnX".into(), NbtTag::Int(12));
    data.insert("SpawnY".into(), NbtTag::Int(70));
    data.insert("SpawnZ".into(), NbtTag::Int(-34));
    data.insert("GameType".into(), NbtTag::Int(1));
    data.insert("DataVersion".into(), NbtTag::Int(5023));
    let mut custom = BTreeMap::new();
    custom.insert("seed_hint".into(), NbtTag::Long(987_654_321));
    data.insert("CustomUnknownTag".into(), NbtTag::Compound(custom));
    let mut game_rules = BTreeMap::new();
    game_rules.insert("keepInventory".into(), NbtTag::String("false".into()));
    game_rules.insert("customRule".into(), NbtTag::String("xyz".into()));
    game_rules.insert("randomTickSpeed".into(), NbtTag::String("3".into()));
    data.insert("GameRules".into(), NbtTag::Compound(game_rules));
    let mut world_gen = BTreeMap::new();
    world_gen.insert("seed".into(), NbtTag::Long(42_424_242));
    world_gen.insert(
        "generatorName".into(),
        NbtTag::String("custom-generator".into()),
    );
    data.insert("WorldGenSettings".into(), NbtTag::Compound(world_gen));
    let mut level_root = BTreeMap::new();
    level_root.insert("Data".into(), NbtTag::Compound(data));
    let mut level_buf = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(level_root), &mut level_buf).unwrap();
    let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&level_buf).unwrap();
    std::fs::write(world_dir.path().join("level.dat"), gz.finish().unwrap()).unwrap();

    let mut meta = LevelMetadata::load_from_dir(world_dir.path());
    assert_eq!(meta.level_name, "roundtrip-world");
    assert_eq!(meta.random_seed, 42_424_242);
    assert_eq!(meta.day_time, 6000);
    assert_eq!((meta.spawn_x, meta.spawn_y, meta.spawn_z), (12, 70, -34));
    assert_eq!(meta.game_type, 1);
    assert_eq!(meta.data_version, 5023);
    meta.time = 424_242;
    let rules = GameRules {
        keep_inventory: true,
        random_tick_speed: 7,
        ..GameRules::default()
    };
    write_level_dat_preserving_unknown(world_dir.path(), &meta, Some(&rules)).unwrap();

    let rewritten = read_level_dat_data(world_dir.path())
        .unwrap()
        .expect("level.dat data present");
    assert_eq!(rewritten.get("Time"), Some(&NbtTag::Long(424_242)));
    assert!(
        rewritten.contains_key("CustomUnknownTag"),
        "unknown tag preserved"
    );
    let NbtTag::Compound(rewritten_rules) = rewritten.get("GameRules").unwrap() else {
        panic!("GameRules compound preserved");
    };
    assert_eq!(
        rewritten_rules.get("customRule"),
        Some(&NbtTag::String("xyz".into())),
        "unknown gamerule preserved"
    );
    assert_eq!(
        rewritten_rules.get("keepInventory"),
        Some(&NbtTag::String("true".into()))
    );
    assert_eq!(
        rewritten_rules.get("randomTickSpeed"),
        Some(&NbtTag::String("7".into()))
    );
    let NbtTag::Compound(rewritten_gen) = rewritten.get("WorldGenSettings").unwrap() else {
        panic!("WorldGenSettings preserved");
    };
    assert_eq!(
        rewritten_gen.get("generatorName"),
        Some(&NbtTag::String("custom-generator".into()))
    );
    let reloaded_meta = LevelMetadata::load_from_dir(world_dir.path());
    assert_eq!(reloaded_meta.time, 424_242);
    assert_eq!(reloaded_meta.random_seed, 42_424_242);

    // --- playerdata roundtrip (gz named NBT, production layout) ------------
    let synth = Arc::new(synthetic_26_3_test_provider());
    let regs = Version26_3Registries::from_provider(synth, true).expect("synthetic registries");
    let stick_id = regs.item_by_name("minecraft:stick").expect("stick item");
    let mut inventory = vec![SavedSlot::default(); 46];
    inventory[36] = SavedSlot {
        count: 5,
        item_id: stick_id,
        components: Default::default(),
    };
    let player = SavedPlayerData {
        x: 12.5,
        y: 70.0,
        z: -34.25,
        yaw: 90.0,
        pitch: -15.0,
        hp: 17.5,
        food: 18,
        saturation: 4.5,
        xp_level: 12,
        xp_progress: 0.5,
        total_xp: 340,
        game_mode: 1,
        inventory,
        selected_hotbar: 3,
        dimension: DimensionId::Nether,
        stats: Default::default(),
        bed_spawn: None,
        advancements: Vec::new(),
        advancement_progress: Vec::new(),
    };
    let uuid = Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
    let mut player_buf = BytesMut::new();
    encode_named_nbt("", &player.to_nbt(&regs), &mut player_buf).unwrap();
    let mut pgz = GzEncoder::new(Vec::new(), flate2::Compression::fast());
    pgz.write_all(&player_buf).unwrap();
    let player_dat_dir = world_dir.path().join("players/data");
    std::fs::create_dir_all(&player_dat_dir).unwrap();
    std::fs::write(
        player_dat_dir.join(format!("{uuid}.dat")),
        pgz.finish().unwrap(),
    )
    .unwrap();

    let mut raw = Vec::new();
    GzDecoder::new(
        std::fs::read(player_dat_dir.join(format!("{uuid}.dat")))
            .unwrap()
            .as_slice(),
    )
    .read_to_end(&mut raw)
    .unwrap();
    let mut cursor = raw.as_slice();
    let (_, tag) = decode_named_nbt(&mut cursor).unwrap();
    let restored = SavedPlayerData::from_nbt(&tag, &regs).expect("playerdata must decode");
    assert_eq!((restored.x, restored.y, restored.z), (12.5, 70.0, -34.25));
    assert_eq!(restored.xp_level, 12);
    assert_eq!(restored.total_xp, 340);
    assert_eq!(restored.game_mode, 1);
    assert_eq!(restored.selected_hotbar, 3);
    assert_eq!(restored.dimension, DimensionId::Nether);
    assert_eq!(restored.inventory[36].item_id, stick_id);
    assert_eq!(restored.inventory[36].count, 5);

    // --- entities/*.mca roundtrip -------------------------------------------
    let cobble_id = regs.item_by_name("minecraft:cobblestone").unwrap();
    let mut mgr = EntityManager::default();
    mgr.spawn_mob_in(DimensionId::Overworld, 42, MobKind::Pig, 12.25, 64.0, 7.5);
    let mut mob = mgr.get(42).expect("spawned pig").clone();
    mob.hp = 8.5;
    mob.body.yaw = 45.0;
    let mob_uuid = mob.uuid;
    let item = DroppedItemEntity {
        entity_id: 7,
        uuid: Uuid::from_u128(7),
        dimension: DimensionId::Overworld,
        x: 8.5,
        y: 64.25,
        z: -3.75,
        vx: 0.05,
        vy: 0.2,
        vz: -0.05,
        stack: rad_core::packet::play::ItemStack {
            count: 12,
            item_id: cobble_id,
            components: Default::default(),
        },
        pickup_delay_ticks: 10,
        age_ticks: 5,
        on_ground: false,
    };
    write_entities_to_world_mca(
        world_dir.path(),
        &[item],
        &[mob],
        &[(DimensionId::Overworld, 0, 0)],
        &regs,
    )
    .unwrap();
    assert!(world_dir.path().join("entities/r.0.0.mca").exists());
    let (loaded_items, loaded_mobs) = load_entities_from_world_mca(world_dir.path(), &regs);
    assert_eq!(loaded_mobs.len(), 1);
    assert_eq!(loaded_mobs[0].kind, MobKind::Pig);
    assert_eq!(loaded_mobs[0].uuid, mob_uuid);
    assert!((loaded_mobs[0].hp - 8.5).abs() < f32::EPSILON);
    assert!((loaded_mobs[0].x - 12.25).abs() < f64::EPSILON);
    assert_eq!(loaded_items.len(), 1);
    assert_eq!(loaded_items[0].stack.item_id, cobble_id);
    assert_eq!(loaded_items[0].stack.count, 12);
    assert_eq!(loaded_items[0].pickup_delay_ticks, 10);
}
