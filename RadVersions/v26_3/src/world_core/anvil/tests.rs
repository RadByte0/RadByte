use super::*;
use rad_core::registry_provider::RegistryProvider as _;

#[test]
fn anvil_mca_and_chunk_mutation_roundtrip() {
    let dir = std::env::temp_dir().join(format!(
        "rad_anvil_test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let mut chunk = ChunkColumn::flat();
    assert_eq!(chunk.get_block(3, 64, 4), 0);
    assert!(chunk.set_block(3, 64, 4, 1));
    assert_eq!(chunk.get_block(3, 64, 4), 1);
    assert!(chunk.dirty);

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let pkt = chunk.to_packet_with(0, 0, &provider);
    assert!(!pkt.data.is_empty());

    let encoded = chunk.encode_storage_bytes().unwrap();
    AnvilRegion::write_chunk_payload(&dir, 0, 0, &encoded).unwrap();
    let read_back = AnvilRegion::read_chunk_payload(&dir, 0, 0).unwrap();
    let decoded = ChunkColumn::decode_storage_bytes_checked_with(&read_back, &provider).unwrap();
    assert_eq!(decoded.get_block(3, 64, 4), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn direct_palette_encoding_handles_over_256_distinct_states() {
    let mut chunk = ChunkColumn::flat();
    // Set 300 distinct block states inside section y=64..79
    for i in 0..300u16 {
        let x = (i % 16) as usize;
        let z = ((i / 16) % 16) as usize;
        let y = 64 + (i / 256) as i32;
        assert!(chunk.set_block(x, y, z, i + 1));
    }
    // Verify storage roundtrip preserves all 300 states
    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let encoded = chunk.encode_storage_bytes().unwrap();
    let decoded = ChunkColumn::decode_storage_bytes_checked_with(&encoded, &provider).unwrap();
    for i in 0..300u16 {
        let x = (i % 16) as usize;
        let z = ((i / 16) % 16) as usize;
        let y = 64 + (i / 256) as i32;
        assert_eq!(decoded.get_block(x, y, z), i + 1);
    }
    // Packet generation must succeed cleanly without truncation/panic
    let pkt = chunk.to_packet_with(0, 0, &provider);
    assert!(!pkt.data.is_empty());
}

#[test]
fn vanilla_mca_nbt_chunk_imports_sections_and_palette() {
    use rad_core::nbt::{NbtTag, encode_named_nbt};
    use std::collections::BTreeMap;

    let mut air = BTreeMap::new();
    air.insert("Name".into(), NbtTag::String("minecraft:air".into()));
    let stone = BTreeMap::from([("Name".into(), NbtTag::String("minecraft:bedrock".into()))]);
    let grass = BTreeMap::from([("Name".into(), NbtTag::String("minecraft:chest".into()))]);

    // Pack section Y = 4 (y = 64..79): index 0 = chest (pal 2), index 1 = bedrock (pal 1), rest air (pal 0).
    // (Palette names are synthetic-provider blocks: the removed
    // mc777 tables are gone, the synthetic provider has no stone/grass.)
    // 4 bits per entry -> 16 entries per i64 -> 256 i64s
    let mut longs = vec![0i64; 256];
    longs[0] = (2i64) | (1i64 << 4);

    let mut bs = BTreeMap::new();
    bs.insert(
        "palette".into(),
        NbtTag::List(vec![
            NbtTag::Compound(air),
            NbtTag::Compound(stone),
            NbtTag::Compound(grass),
        ]),
    );
    bs.insert("data".into(), NbtTag::LongArray(longs));

    let mut sec4 = BTreeMap::new();
    sec4.insert("Y".into(), NbtTag::Byte(4));
    sec4.insert("block_states".into(), NbtTag::Compound(bs));

    let mut root = BTreeMap::new();
    root.insert(
        "sections".into(),
        NbtTag::List(vec![NbtTag::Compound(sec4)]),
    );

    let mut nbt_buf = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(root), &mut nbt_buf).unwrap();

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&nbt_buf).unwrap();
    let compressed = enc.finish().unwrap();

    let dir = std::env::temp_dir().join(format!(
        "radbyte_vanilla_mca_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    AnvilRegion::write_chunk_payload(&dir, 0, 0, &compressed).unwrap();

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let payload = AnvilRegion::read_chunk_payload(&dir, 0, 0).unwrap();
    let decoded = ChunkColumn::decode_storage_bytes_checked_with(&payload, &provider).unwrap();
    assert_eq!(
        decoded.get_block(0, 64, 0),
        provider
            .block_by_name("minecraft:chest")
            .unwrap()
            .default_state
    );
    assert_eq!(
        decoded.get_block(1, 64, 0),
        provider
            .block_by_name("minecraft:bedrock")
            .unwrap()
            .default_state
    );
    assert_eq!(decoded.get_block(2, 64, 0), 0); // air

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vanilla_nbt_chunk_rejects_unknown_block_name_instead_of_stone() {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use rad_core::nbt::{NbtTag, encode_named_nbt};
    use std::collections::BTreeMap;
    use std::io::Write;

    let mut p0 = BTreeMap::new();
    p0.insert(
        "Name".into(),
        NbtTag::String("minecraft:nonexistent_modded_block_xyz".into()),
    );
    let mut bs = BTreeMap::new();
    bs.insert("palette".into(), NbtTag::List(vec![NbtTag::Compound(p0)]));

    let mut sec4 = BTreeMap::new();
    sec4.insert("Y".into(), NbtTag::Byte(4));
    sec4.insert("block_states".into(), NbtTag::Compound(bs));

    let mut root = BTreeMap::new();
    root.insert(
        "sections".into(),
        NbtTag::List(vec![NbtTag::Compound(sec4)]),
    );

    let mut nbt_buf = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(root), &mut nbt_buf).unwrap();

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&nbt_buf).unwrap();
    let compressed = enc.finish().unwrap();

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    assert!(
        ChunkColumn::decode_storage_bytes_checked_with(&compressed, &provider).is_err(),
        "unknown vanilla block name must be rejected rather than silently mapped to stone"
    );
}

#[test]
fn vanilla_import_preserves_properties_metadata_biomes_and_separates_rad1() {
    use rad_core::nbt::{NbtTag, encode_named_nbt};
    use std::collections::BTreeMap;

    let mut props = BTreeMap::new();
    props.insert("age".into(), NbtTag::String("7".into()));
    let mut p_wheat = BTreeMap::new();
    p_wheat.insert("Name".into(), NbtTag::String("minecraft:wheat".into()));
    p_wheat.insert("Properties".into(), NbtTag::Compound(props));

    let mut bs = BTreeMap::new();
    bs.insert(
        "palette".into(),
        NbtTag::List(vec![NbtTag::Compound(p_wheat)]),
    );

    let mut biomes = BTreeMap::new();
    biomes.insert(
        "palette".into(),
        NbtTag::List(vec![NbtTag::String("minecraft:plains".into())]),
    );

    let mut sec4 = BTreeMap::new();
    sec4.insert("Y".into(), NbtTag::Byte(4));
    sec4.insert("block_states".into(), NbtTag::Compound(bs));
    sec4.insert("biomes".into(), NbtTag::Compound(biomes));

    let mut be = BTreeMap::new();
    be.insert("id".into(), NbtTag::String("minecraft:chest".into()));
    be.insert("x".into(), NbtTag::Int(1));
    be.insert("y".into(), NbtTag::Int(64));
    be.insert("z".into(), NbtTag::Int(2));

    let mut root = BTreeMap::new();
    root.insert("DataVersion".into(), NbtTag::Int(5023));
    root.insert(
        "sections".into(),
        NbtTag::List(vec![NbtTag::Compound(sec4)]),
    );
    root.insert(
        "block_entities".into(),
        NbtTag::List(vec![NbtTag::Compound(be)]),
    );

    let mut nbt_buf = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(root), &mut nbt_buf).unwrap();

    assert_eq!(detect_storage_format(&nbt_buf), StorageFormat::VanillaAnvil);
    assert_eq!(detect_storage_format(b"RAD1\x00"), StorageFormat::Rad1);

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let imported =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&nbt_buf, &provider)
            .unwrap();
    assert_eq!(imported.data_version, Some(5023));
    assert_eq!(imported.block_entities.len(), 1);
    assert_eq!(
        imported.section_biomes,
        vec![(4, vec!["minecraft:plains".to_owned()])]
    );
    // The synthetic provider maps the wheat `age=7` property onto
    // the block's state range (min + 7), preserving the property
    // through import the way the old mc777 tables did.
    assert_eq!(
        imported.column.get_block(0, 64, 0),
        provider.block_by_name("minecraft:wheat").unwrap().min_state + 7
    );
}

#[test]
fn dynamic_block_and_sky_lighting_propagate_from_torch() {
    // The synthetic provider has no torch block; fire emits 15 and is
    // transparent, so it stands in as the light source (levels shift
    // by +1 vs a 14-emission torch: 15/14/13).
    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let fire = provider
        .block_by_name("minecraft:fire")
        .unwrap()
        .default_state;
    let mut col = ChunkColumn::flat();
    // Place the light source in air at (4, 64, 4) -> section 8 (y=64..79), light section 9.
    assert!(col.set_block(4, 64, 4, fire));
    let pkt = col.to_packet_with(0, 0, &provider);

    let block_mask = u32::from_le_bytes(pkt.block_light_mask.clone().try_into().unwrap());
    assert_ne!(
        block_mask & (1u32 << 9),
        0,
        "section 9 should have block light"
    );
    let block_arr_idx = (block_mask & ((1u32 << 9) - 1)).count_ones() as usize;
    let sec9_block = &pkt.block_lights[block_arr_idx];
    assert_eq!(get_nibble(sec9_block, 4, 0, 4), 15);
    assert_eq!(get_nibble(sec9_block, 5, 0, 4), 14);
    assert_eq!(get_nibble(sec9_block, 6, 0, 4), 13);

    // Skylight above grass (y=64) should be 15, while below stone (y=60) should be 0.
    let sky_mask = u32::from_le_bytes(pkt.sky_light_mask.clone().try_into().unwrap());
    assert_ne!(sky_mask & (1u32 << 9), 0);
    assert_eq!(
        sky_mask & (1u32 << 7),
        0,
        "underground section 7 has no skylight"
    );
}

#[test]
fn vanilla_export_preserves_unknown_fields_and_roundtrips_mca() {
    // Synthetic-provider blocks stand in for the removed mc777
    // tables: bedrock (palette), wheat, redstone_wire, chest, lever.
    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let bedrock_state = provider
        .block_by_name("minecraft:bedrock")
        .unwrap()
        .default_state;
    let chest_state = provider
        .block_by_name("minecraft:chest")
        .unwrap()
        .default_state;
    let lever_state = provider
        .block_by_name("minecraft:lever")
        .unwrap()
        .default_state
        + 1;
    use rad_core::nbt::{NbtTag, decode_named_nbt, encode_named_nbt};
    use std::collections::BTreeMap;

    let uniq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_root = std::env::temp_dir().join(format!("rad_vanilla_export_{uniq}"));
    let src_world = tmp_root.join("src_vanilla");
    let rad_world = tmp_root.join("rad_sidecar");
    let dst_world = tmp_root.join("dst_vanilla");
    std::fs::create_dir_all(&src_world).unwrap();
    std::fs::create_dir_all(&rad_world).unwrap();
    std::fs::create_dir_all(&dst_world).unwrap();

    // Build a realistic vanilla Anvil NBT chunk with unknown root and section fields.
    let mut p_stone = BTreeMap::new();
    p_stone.insert("Name".into(), NbtTag::String("minecraft:bedrock".into()));
    let mut bs4 = BTreeMap::new();
    bs4.insert(
        "palette".into(),
        NbtTag::List(vec![NbtTag::Compound(p_stone)]),
    );

    let mut biomes4 = BTreeMap::new();
    biomes4.insert(
        "palette".into(),
        NbtTag::List(vec![NbtTag::String("minecraft:plains".into())]),
    );

    let mut sec4 = BTreeMap::new();
    sec4.insert("Y".into(), NbtTag::Byte(4));
    sec4.insert("block_states".into(), NbtTag::Compound(bs4));
    sec4.insert("biomes".into(), NbtTag::Compound(biomes4.clone()));
    sec4.insert("BlockLight".into(), NbtTag::ByteArray(vec![0x12; 2048]));
    sec4.insert("SkyLight".into(), NbtTag::ByteArray(vec![-1i8; 2048]));
    sec4.insert(
        "CustomSecTag".into(),
        NbtTag::String("keep_sec_meta".into()),
    );

    let mut heightmaps = BTreeMap::new();
    heightmaps.insert(
        "MOTION_BLOCKING".into(),
        NbtTag::LongArray(vec![11, 22, 33]),
    );

    let mut structures = BTreeMap::new();
    structures.insert("starts".into(), NbtTag::Compound(BTreeMap::new()));

    let mut be = BTreeMap::new();
    be.insert("id".into(), NbtTag::String("minecraft:chest".into()));
    be.insert("x".into(), NbtTag::Int(5));
    be.insert("y".into(), NbtTag::Int(65));
    be.insert("z".into(), NbtTag::Int(6));

    let mut custom_meta = BTreeMap::new();
    custom_meta.insert("seed_hint".into(), NbtTag::Long(987_654_321));

    let mut root = BTreeMap::new();
    root.insert("DataVersion".into(), NbtTag::Int(5023));
    root.insert("xPos".into(), NbtTag::Int(1));
    root.insert("yPos".into(), NbtTag::Int(-4));
    root.insert("zPos".into(), NbtTag::Int(-1));
    root.insert("Status".into(), NbtTag::String("minecraft:full".into()));
    root.insert("InhabitedTime".into(), NbtTag::Long(42_000));
    root.insert("LastUpdate".into(), NbtTag::Long(99_999));
    root.insert("Heightmaps".into(), NbtTag::Compound(heightmaps.clone()));
    root.insert("structures".into(), NbtTag::Compound(structures.clone()));
    root.insert("entities".into(), NbtTag::List(vec![]));
    root.insert(
        "block_entities".into(),
        NbtTag::List(vec![NbtTag::Compound(be.clone())]),
    );
    root.insert("CustomMeta".into(), NbtTag::Compound(custom_meta.clone()));
    root.insert(
        "sections".into(),
        NbtTag::List(vec![NbtTag::Compound(sec4)]),
    );

    let mut orig_nbt = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(root), &mut orig_nbt).unwrap();
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&orig_nbt).unwrap();
    let orig_zlib = enc.finish().unwrap();
    AnvilRegion::write_chunk_payload(&src_world, 1, -1, &orig_zlib).unwrap();

    // Import from source vanilla .mca, mutate blocks, save RAD1 sidecar, and reload RAD1.
    let src_payload = AnvilRegion::read_chunk_payload_checked(&src_world, 1, -1)
        .unwrap()
        .expect("source vanilla chunk present");
    let mut dec = ZlibDecoder::new(&src_payload[..]);
    let mut src_raw_nbt = Vec::new();
    dec.read_to_end(&mut src_raw_nbt).unwrap();
    let imported =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&src_raw_nbt, &provider)
            .unwrap();
    let mut col = imported.column;
    assert_eq!(col.get_block(0, 64, 0), bedrock_state);

    let wheat_def = provider.block_by_name("minecraft:wheat").unwrap();
    let wheat_age5 = wheat_def.min_state + 5;
    let wire_def = provider.block_by_name("minecraft:redstone_wire").unwrap();
    let wire_max = wire_def.max_state;
    assert!(col.set_block(1, 65, 1, wheat_age5));
    assert!(col.set_block(2, 66, 2, chest_state));
    assert!(col.set_block(3, 64, 3, wire_max));
    assert!(col.set_block(4, 64, 4, lever_state));

    // Roundtrip through RAD1 sidecar storage.
    let rad1_zlib = col.encode_storage_bytes().unwrap();
    AnvilRegion::write_chunk_payload(&rad_world, 1, -1, &rad1_zlib).unwrap();
    let rad1_loaded_payload = AnvilRegion::read_chunk_payload_checked(&rad_world, 1, -1)
        .unwrap()
        .unwrap();
    let mut rad1_raw = Vec::new();
    ZlibDecoder::new(&rad1_loaded_payload[..])
        .read_to_end(&mut rad1_raw)
        .unwrap();
    assert_eq!(detect_storage_format(&rad1_raw), StorageFormat::Rad1);
    let rad1_col =
        ChunkColumn::decode_storage_bytes_checked_with(&rad1_loaded_payload, &provider).unwrap();

    // Export modified RAD1 chunk back into standard vanilla Anvil .mca using original NBT template.
    let exported_zlib = rad1_col
        .export_to_vanilla_storage_bytes_with(Some(&src_raw_nbt), 1, -1, &provider)
        .unwrap();
    AnvilRegion::write_chunk_payload(&dst_world, 1, -1, &exported_zlib).unwrap();

    // Independent verification of the exported .mca raw NBT AST & re-import.
    let dst_payload = AnvilRegion::read_chunk_payload_checked(&dst_world, 1, -1)
        .unwrap()
        .expect("exported vanilla chunk present");
    let mut dst_raw_nbt = Vec::new();
    ZlibDecoder::new(&dst_payload[..])
        .read_to_end(&mut dst_raw_nbt)
        .unwrap();
    assert_eq!(
        detect_storage_format(&dst_raw_nbt),
        StorageFormat::VanillaAnvil
    );

    let mut cursor = &dst_raw_nbt[..];
    let (root_name, NbtTag::Compound(dst_root)) = decode_named_nbt(&mut cursor).unwrap() else {
        panic!("exported payload must be a named NBT compound");
    };
    assert_eq!(root_name, "");
    assert_eq!(dst_root.get("DataVersion"), Some(&NbtTag::Int(5023)));
    assert_eq!(dst_root.get("InhabitedTime"), Some(&NbtTag::Long(42_000)));
    assert_eq!(dst_root.get("LastUpdate"), Some(&NbtTag::Long(99_999)));
    // MOTION_BLOCKING is recomputed from the mutated column on export
    // (every column tops out at y=79, i.e. height value 79 - (-64) + 1 = 144);
    // the stale template longs must not survive a dirty save.
    let mut expected_mb = vec![0i64; 37];
    for col_idx in 0..256usize {
        expected_mb[col_idx / 7] |= 144i64 << ((col_idx % 7) * 9);
    }
    assert_eq!(
        dst_root.get("Heightmaps"),
        Some(&NbtTag::Compound(BTreeMap::from([(
            "MOTION_BLOCKING".to_owned(),
            NbtTag::LongArray(expected_mb),
        )])))
    );
    // Template light survived as bytes, but the column was edited after
    // import, so the export must mark the light stale for relighting.
    assert_eq!(dst_root.get("isLightOn"), Some(&NbtTag::Byte(0)));
    assert_eq!(
        dst_root.get("structures"),
        Some(&NbtTag::Compound(structures))
    );
    assert_eq!(
        dst_root.get("CustomMeta"),
        Some(&NbtTag::Compound(custom_meta))
    );
    assert_eq!(
        dst_root.get("block_entities"),
        Some(&NbtTag::List(vec![NbtTag::Compound(be)]))
    );

    let NbtTag::List(dst_sections) = dst_root.get("sections").unwrap() else {
        panic!("sections list missing");
    };
    let sec4_out = dst_sections
        .iter()
        .find_map(|s| match s {
            NbtTag::Compound(m) if m.get("Y") == Some(&NbtTag::Byte(4)) => Some(m),
            _ => None,
        })
        .expect("section Y=4 must be present");
    assert_eq!(sec4_out.get("biomes"), Some(&NbtTag::Compound(biomes4)));
    assert_eq!(
        sec4_out.get("BlockLight"),
        Some(&NbtTag::ByteArray(vec![0x12; 2048]))
    );
    assert_eq!(
        sec4_out.get("SkyLight"),
        Some(&NbtTag::ByteArray(vec![-1i8; 2048]))
    );
    assert_eq!(
        sec4_out.get("CustomSecTag"),
        Some(&NbtTag::String("keep_sec_meta".into()))
    );

    // Re-import exported vanilla NBT and verify all mutated & untouched blocks.
    let reimported =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&dst_raw_nbt, &provider)
            .unwrap();
    assert_eq!(reimported.data_version, Some(5023));
    assert_eq!(reimported.column.get_block(0, 64, 0), bedrock_state);
    assert_eq!(reimported.column.get_block(1, 65, 1), wheat_age5);
    assert_eq!(reimported.column.get_block(2, 66, 2), chest_state);
    assert_eq!(reimported.column.get_block(3, 64, 3), wire_max);
    assert_eq!(reimported.column.get_block(4, 64, 4), lever_state);

    let _ = std::fs::remove_dir_all(&tmp_root);
}

#[test]
fn stored_light_is_trusted_only_when_chunk_is_lit_and_full() {
    use rad_core::nbt::{NbtTag, encode_named_nbt};
    use std::collections::BTreeMap;

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let build = |light_on: Option<i8>, status: Option<&str>| {
        let mut section = BTreeMap::new();
        section.insert("Y".to_owned(), NbtTag::Byte(4));
        section.insert("SkyLight".to_owned(), NbtTag::ByteArray(vec![-1i8; 2048]));
        section.insert("BlockLight".to_owned(), NbtTag::ByteArray(vec![3i8; 2048]));
        let mut root = BTreeMap::new();
        if let Some(lit) = light_on {
            root.insert("isLightOn".to_owned(), NbtTag::Byte(lit));
        }
        if let Some(status) = status {
            root.insert("Status".to_owned(), NbtTag::String(status.to_owned()));
        }
        root.insert(
            "sections".to_owned(),
            NbtTag::List(vec![NbtTag::Compound(section)]),
        );
        let mut buf = BytesMut::new();
        encode_named_nbt("", &NbtTag::Compound(root), &mut buf).unwrap();
        buf.to_vec()
    };
    let import = |raw: &[u8]| {
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(raw, &provider).unwrap()
    };

    // Lit and full: stored light is trusted and re-exported as lit.
    let trusted = import(&build(Some(1), Some("minecraft:full")));
    assert!(trusted.column.vanilla_light.is_some());
    let reexported = trusted
        .column
        .export_to_vanilla_nbt_with(None, 0, 0, &provider)
        .unwrap();
    let (_, NbtTag::Compound(root)) =
        rad_core::nbt::decode_named_nbt(&mut reexported.as_slice()).unwrap()
    else {
        panic!("exported chunk must be a named compound");
    };
    assert_eq!(root.get("isLightOn"), Some(&NbtTag::Byte(1)));

    // Unset/false marker or non-full status: light is not trusted, and the
    // re-export marks the chunk unlit so it is relit on the next load. This
    // asserts the pre-relight state only; `relit_chunk_saves_as_lit` covers
    // saving once the light engine has produced the new arrays.
    for (light_on, status) in [
        (None, Some("minecraft:full")),
        (Some(0), Some("minecraft:full")),
        (Some(1), Some("minecraft:features")),
        (Some(1), None),
    ] {
        let imported = import(&build(light_on, status));
        assert!(
            imported.column.vanilla_light.is_none(),
            "stored light must not be trusted for isLightOn={light_on:?} status={status:?}"
        );
        let exported = imported
            .column
            .export_to_vanilla_nbt_with(None, 0, 0, &provider)
            .unwrap();
        let (_, NbtTag::Compound(root)) =
            rad_core::nbt::decode_named_nbt(&mut exported.as_slice()).unwrap()
        else {
            panic!("exported chunk must be a named compound");
        };
        assert_eq!(root.get("isLightOn"), Some(&NbtTag::Byte(0)));
    }
}

#[test]
fn relit_chunk_saves_as_lit() {
    use rad_core::nbt::{NbtTag, encode_named_nbt};
    use std::collections::BTreeMap;

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    // `isLightOn=0` marks the stored arrays stale even for a full chunk.
    let mut section = BTreeMap::new();
    section.insert("Y".to_owned(), NbtTag::Byte(4));
    section.insert("SkyLight".to_owned(), NbtTag::ByteArray(vec![-1i8; 2048]));
    section.insert("BlockLight".to_owned(), NbtTag::ByteArray(vec![3i8; 2048]));
    let mut root = BTreeMap::new();
    root.insert("isLightOn".to_owned(), NbtTag::Byte(0));
    root.insert(
        "Status".to_owned(),
        NbtTag::String("minecraft:full".to_owned()),
    );
    root.insert(
        "sections".to_owned(),
        NbtTag::List(vec![NbtTag::Compound(section)]),
    );
    let mut buf = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(root), &mut buf).unwrap();

    let imported =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&buf, &provider).unwrap();
    assert!(
        imported.column.vanilla_light.is_none(),
        "isLightOn=0 must discard the stored arrays"
    );

    // The world light engine relights the chunk and the save path passes the
    // result as the light override: the saved chunk is then marked lit. This
    // is the anvil half of C4; the engine half is covered by the light tests
    // in world_core/light.rs.
    let mut sky = vec![[0u8; 2048]; OVERWORLD_SECTIONS + 2];
    sky[OVERWORLD_SECTIONS + 1].fill(0xFF);
    let relit = VanillaChunkLight {
        sky_sections: sky,
        block_sections: vec![[0u8; 2048]; OVERWORLD_SECTIONS + 2],
    };
    let exported = imported
        .column
        .export_to_vanilla_storage_bytes_for_dimension_with_light(
            None,
            0,
            0,
            &provider,
            crate::world::worldgen::DimensionId::Overworld,
            Some(&relit),
        )
        .unwrap();
    let mut raw = Vec::new();
    ZlibDecoder::new(&exported[..])
        .read_to_end(&mut raw)
        .unwrap();
    let (_, NbtTag::Compound(root)) = rad_core::nbt::decode_named_nbt(&mut raw.as_slice()).unwrap()
    else {
        panic!("exported chunk must be a named compound");
    };
    assert_eq!(root.get("isLightOn"), Some(&NbtTag::Byte(1)));
}

#[test]
fn vanilla_import_tracks_unmapped_properties_without_panicking() {
    use rad_core::nbt::{NbtTag, encode_named_nbt};
    use std::collections::BTreeMap;

    // Wheat with a recognised property (age) plus one the provider cannot
    // honour: age must still map, the bogus property must be reported in
    // `unmapped_properties` instead of vanishing silently.
    let mut props = BTreeMap::new();
    props.insert("age".into(), NbtTag::String("3".into()));
    props.insert("bogus".into(), NbtTag::String("x".into()));
    let mut p_wheat = BTreeMap::new();
    p_wheat.insert("Name".into(), NbtTag::String("minecraft:wheat".into()));
    p_wheat.insert("Properties".to_owned(), NbtTag::Compound(props));

    let mut bs = BTreeMap::new();
    bs.insert(
        "palette".into(),
        NbtTag::List(vec![NbtTag::Compound(p_wheat)]),
    );
    let mut sec4 = BTreeMap::new();
    sec4.insert("Y".into(), NbtTag::Byte(4));
    sec4.insert("block_states".into(), NbtTag::Compound(bs));
    let mut root = BTreeMap::new();
    root.insert(
        "sections".into(),
        NbtTag::List(vec![NbtTag::Compound(sec4)]),
    );
    let mut nbt_buf = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(root), &mut nbt_buf).unwrap();

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let imported =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&nbt_buf, &provider)
            .unwrap();
    assert_eq!(
        imported.column.get_block(0, 64, 0),
        provider.block_by_name("minecraft:wheat").unwrap().min_state + 3
    );
    assert_eq!(
        imported.unmapped_properties,
        vec!["minecraft:wheat[bogus=x]".to_owned()]
    );

    // Malformed payloads are errors, never panics.
    assert!(
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&[0x0A, 0x00], &provider)
            .is_err()
    );
    assert!(ChunkColumn::decode_storage_bytes_checked_with(b"not zlib", &provider).is_err());
}

#[test]
fn structure_starts_and_references_export_import_roundtrip_preserving_foreign_tags() {
    use crate::world_core::worldgen::vanilla::structures::{
        BoundingBox, PersistedStructureStart, pack_chunk_pos,
    };
    use rad_core::nbt::{NbtTag, decode_named_nbt, encode_named_nbt};
    use std::collections::BTreeMap;

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let mut col = ChunkColumn::flat();
    col.structure_starts = vec![
        PersistedStructureStart {
            kind_id: "minecraft:village_plains".to_owned(),
            chunk_x: 2,
            chunk_z: -3,
            pieces: vec![BoundingBox {
                min_x: 24,
                min_y: MIN_WORLD_Y,
                min_z: -56,
                max_x: 60,
                max_y: MAX_WORLD_Y_MINUS_1,
                max_z: -20,
            }],
            references: vec![(1, -3), (2, -3), (2, -2)],
        },
        PersistedStructureStart {
            kind_id: "minecraft:mineshaft".to_owned(),
            chunk_x: 2,
            chunk_z: -3,
            pieces: vec![BoundingBox {
                min_x: 32,
                min_y: 10,
                min_z: -48,
                max_x: 48,
                max_y: 40,
                max_z: -32,
            }],
            references: vec![(2, -3)],
        },
        PersistedStructureStart {
            kind_id: "minecraft:ancient_city".to_owned(),
            chunk_x: 2,
            chunk_z: -3,
            pieces: vec![BoundingBox {
                min_x: 20,
                min_y: -80,
                min_z: -60,
                max_x: 52,
                max_y: -20,
                max_z: -28,
            }],
            references: vec![(1, -4), (2, -3)],
        },
    ];
    col.structure_references = BTreeMap::from([
        (
            "minecraft:village_plains".to_owned(),
            vec![(1, -3), (2, -3), (2, -2)],
        ),
        ("minecraft:mineshaft".to_owned(), vec![(2, -3)]),
        ("minecraft:ancient_city".to_owned(), vec![(1, -4), (2, -3)]),
    ]);

    // Template carries a foreign start (no chunk coords, so it is preserved but
    // not imported), a foreign reference value, and an unrelated structures
    // field. All must survive the merge untouched.
    let foreign_start = NbtTag::Compound(BTreeMap::from([
        ("id".to_owned(), NbtTag::String("minecraft:unknown".into())),
        ("Custom".to_owned(), NbtTag::Long(7)),
    ]));
    let foreign_reference = NbtTag::String("keep".into());
    let mut template_starts = BTreeMap::new();
    template_starts.insert("minecraft:unknown".to_owned(), foreign_start.clone());
    let mut template_references = BTreeMap::new();
    template_references.insert("minecraft:unknown".to_owned(), foreign_reference.clone());
    let mut template_structures = BTreeMap::new();
    template_structures.insert("starts".to_owned(), NbtTag::Compound(template_starts));
    template_structures.insert(
        "References".to_owned(),
        NbtTag::Compound(template_references),
    );
    template_structures.insert("Other".to_owned(), NbtTag::String("keep".into()));
    let mut template_root = BTreeMap::new();
    template_root.insert(
        "structures".to_owned(),
        NbtTag::Compound(template_structures),
    );
    let mut template_raw = BytesMut::new();
    encode_named_nbt("", &NbtTag::Compound(template_root), &mut template_raw).unwrap();

    let raw = col
        .export_to_vanilla_nbt_with(Some(&template_raw), 2, -3, &provider)
        .unwrap();
    let (_, NbtTag::Compound(root)) = decode_named_nbt(&mut raw.as_slice()).unwrap() else {
        panic!("exported chunk must be a named compound");
    };
    let Some(NbtTag::Compound(structures)) = root.get("structures") else {
        panic!("structures tag missing");
    };
    let Some(NbtTag::Compound(starts)) = structures.get("starts") else {
        panic!("starts compound missing");
    };
    assert_eq!(starts.get("minecraft:unknown"), Some(&foreign_start));
    assert_eq!(
        starts.get("minecraft:village_plains"),
        Some(&col.structure_starts[0].to_nbt())
    );
    let Some(NbtTag::Compound(references)) = structures.get("References") else {
        panic!("References compound missing");
    };
    assert_eq!(
        references.get("minecraft:unknown"),
        Some(&foreign_reference)
    );
    assert_eq!(
        references.get("minecraft:village_plains"),
        Some(&NbtTag::LongArray(vec![
            pack_chunk_pos(1, -3),
            pack_chunk_pos(2, -3),
            pack_chunk_pos(2, -2),
        ]))
    );
    assert_eq!(
        structures.get("Other"),
        Some(&NbtTag::String("keep".into()))
    );

    let imported =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&raw, &provider).unwrap();
    // Import yields starts in compound-key (structure id) order.
    let mut expected_starts = col.structure_starts.clone();
    expected_starts.sort_by(|a, b| a.kind_id.cmp(&b.kind_id));
    assert_eq!(imported.column.structure_starts, expected_starts);
    assert_eq!(
        imported.column.structure_references,
        col.structure_references
    );
}

#[test]
fn template_entities_export_as_entities_list_and_reimport() {
    use crate::world_core::worldgen::vanilla::structures::TemplateEntitySpawn;
    use rad_core::nbt::{NbtTag, decode_named_nbt};
    use std::collections::BTreeMap;

    let provider = crate::world_core::test_support::synthetic_26_3_test_provider();
    let mut col = ChunkColumn::flat();
    let entities = vec![
        TemplateEntitySpawn {
            entity_type: "minecraft:villager".to_owned(),
            position: [12.5, 64.0, -3.25],
            rotation: [90.0, 0.0],
            nbt: Some(NbtTag::Compound(BTreeMap::from([(
                "Profession".to_owned(),
                NbtTag::String("minecraft:farmer".into()),
            )]))),
        },
        TemplateEntitySpawn {
            entity_type: "minecraft:witch".to_owned(),
            position: [0.0, 70.0, 1.0],
            rotation: [0.0, 0.0],
            nbt: None,
        },
    ];
    col.entities = entities.clone();

    let raw = col
        .export_to_vanilla_nbt_with(None, 0, 0, &provider)
        .unwrap();
    let (_, NbtTag::Compound(root)) = decode_named_nbt(&mut raw.as_slice()).unwrap() else {
        panic!("exported chunk must be a named compound");
    };
    let Some(NbtTag::List(list)) = root.get("Entities") else {
        panic!("Entities list missing");
    };
    assert_eq!(list.len(), 2);
    let Some(NbtTag::Compound(first)) = list.first() else {
        panic!("entity entries are compounds");
    };
    assert_eq!(
        first.get("id"),
        Some(&NbtTag::String("minecraft:villager".into()))
    );
    assert_eq!(
        first.get("Pos"),
        Some(&NbtTag::List(vec![
            NbtTag::Double(12.5),
            NbtTag::Double(64.0),
            NbtTag::Double(-3.25),
        ]))
    );
    assert_eq!(
        first.get("Profession"),
        Some(&NbtTag::String("minecraft:farmer".into()))
    );

    let imported =
        ChunkColumn::decode_vanilla_nbt_chunk_with_metadata_and_provider(&raw, &provider).unwrap();
    assert_eq!(imported.column.entities, entities);

    // An empty column leaves a template `Entities` list untouched.
    let preserved = NbtTag::List(vec![NbtTag::Compound(BTreeMap::from([(
        "id".to_owned(),
        NbtTag::String("minecraft:pig".into()),
    )]))]);
    let mut template_root = BTreeMap::new();
    template_root.insert("Entities".to_owned(), preserved.clone());
    let mut template_raw = BytesMut::new();
    rad_core::nbt::encode_named_nbt("", &NbtTag::Compound(template_root), &mut template_raw)
        .unwrap();
    let passthrough = ChunkColumn::flat()
        .export_to_vanilla_nbt_with(Some(&template_raw), 0, 0, &provider)
        .unwrap();
    let (_, NbtTag::Compound(root)) = decode_named_nbt(&mut passthrough.as_slice()).unwrap() else {
        panic!("exported chunk must be a named compound");
    };
    assert_eq!(root.get("Entities"), Some(&preserved));
}
