//! Integration tests relocated from `worldgen.rs` unit tests (Wave 19):
//! the ignored perf/soak baselines exercise `WorldState`, `WorldSim`, and
//! `EntityManager`, which stayed in this crate when worldgen moved to
//! `rad_world::worldgen`. Assertions/prints are preserved verbatim.

use std::sync::Arc;

use rad_version_26_3::gameplay::entity::{EntityManager, MobKind};
use rad_version_26_3::registries::{Version26_3Registries, synthetic_26_3_test_provider};
use rad_version_26_3::world::WorldState;
use rad_version_26_3::world::sim::{SimulationArea, WorldSim};
use rad_version_26_3::world::worldgen::{
    DimensionId, GroundCoverPalette, WorldgenPalette, generate_seeded_chunk_with,
};

#[test]
#[ignore = "performance baseline benchmark"]
fn performance_baseline_chunkgen() {
    let provider = Arc::new(synthetic_26_3_test_provider());
    let registries = Arc::new(Version26_3Registries::from_provider(provider, true).unwrap());
    let palette = WorldgenPalette {
        air: 0,
        bedrock: 1,
        stone: 2,
        deepslate: 3,
        dirt: 4,
        grass_block: 5,
        sand: 6,
        sandstone: 7,
        chiseled_sandstone: 7,
        gravel: 7,
        packed_ice: 7,
        dark_oak_planks: 7,
        snow_block: 7,
        terracotta: 7,
        emerald_ore: 9,
        end_portal_frame: 2,
        water: 8,
        lava: 8,
        coal_ore: 9,
        iron_ore: 9,
        copper_ore: 9,
        gold_ore: 9,
        redstone_ore: 9,
        lapis_ore: 9,
        diamond_ore: 9,
        deepslate_diamond_ore: 9,
        deepslate_coal_ore: 7,
        deepslate_iron_ore: 8,
        deepslate_copper_ore: 8,
        deepslate_gold_ore: 8,
        deepslate_redstone_ore: 7,
        deepslate_emerald_ore: 9,
        deepslate_lapis_ore: 7,
        oak_log: 10,
        oak_leaves: 11,
        birch_log: 10,
        birch_leaves: 11,
        spruce_log: 10,
        spruce_leaves: 11,
        jungle_log: 10,
        jungle_leaves: 11,
        acacia_log: 10,
        acacia_leaves: 11,
        dark_oak_log: 10,
        dark_oak_leaves: 11,
        cherry_log: 10,
        cherry_leaves: 11,
        mangrove_log: 10,
        mangrove_leaves: 11,
        pale_oak_log: 10,
        pale_oak_leaves: 11,
        oak_planks: 10,
        cobblestone: 2,
        mossy_cobblestone: 2,
        obsidian: 2,
        crying_obsidian: 2,
        gold_block: 2,
        chest: 10,
        spawner: 2,
        short_grass: 0,
        dandelion: 0,
        poppy: 0,
        cactus: 0,
        tnt: 2,
        orange_terracotta: 2,
        blue_terracotta: 2,
        crafting_table: 10,
        furnace: 2,
        glass: 0,
        nether_bricks: 12,
        stone_bricks: 2,
        purpur_block: 13,
        chorus_plant: 13,
        nether_quartz_ore: 12,
        nether_gold_ore: 12,
        ancient_debris: 12,
        soul_sand: 12,
        basalt: 12,
        blackstone: 12,
        crimson_nylium: 12,
        warped_nylium: 12,
        glowstone: 12,
        prismarine: 12,
        prismarine_bricks: 12,
        dark_prismarine: 12,
        sea_lantern: 12,
        netherrack: 12,
        end_stone: 13,
        sugar_cane: 12,
        kelp: 12,
        moss_block: 12,
        pointed_dripstone: 12,
        sculk: 12,
        ground_cover: GroundCoverPalette::default(),
        biomes: rad_version_26_3::world::vanilla::biome_ids::BiomeIds::default(),
    };
    let t0 = std::time::Instant::now();
    for cx in -2..=2 {
        for cz in -2..=2 {
            let _ = generate_seeded_chunk_with(42, DimensionId::Overworld, cx, cz, &palette);
        }
    }
    let gen_elapsed = t0.elapsed();

    let mut world = WorldState::new_with_registries(None, registries.clone());
    let t1 = std::time::Instant::now();
    let mut total_bytes = 0usize;
    for cx in -2..=2 {
        for cz in -2..=2 {
            let pkt = world.chunk_packet(cx, cz);
            let mut out = bytes::BytesMut::new();
            rad_core::codec::encode_packet(&pkt, &mut out).unwrap();
            total_bytes += out.len();
        }
    }
    let enc_elapsed = t1.elapsed();

    let sim_dir = std::env::temp_dir().join(format!("rad_perf_save_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sim_dir);
    let mut save_world = WorldState::new_with_registries(Some(sim_dir.clone()), registries.clone());
    for cx in -2..=2 {
        for cz in -2..=2 {
            let _ = save_world.set_block(cx * 16, 64, cz * 16, 1);
        }
    }
    let t_save = std::time::Instant::now();
    let saved_count = save_world.save_dirty_chunks().unwrap();
    let save_elapsed = t_save.elapsed();
    let _ = std::fs::remove_dir_all(&sim_dir);

    let mut sim = WorldSim::default();
    let area = SimulationArea::new(2, [(DimensionId::Overworld, 0.0, 0.0)]);
    let t_sim = std::time::Instant::now();
    for tick in 1..=100u64 {
        let _ = sim.step_in_area(&mut world, tick, &area);
    }
    let sim_elapsed = t_sim.elapsed();

    println!(
        "PERF_BASELINE: seeded_25_chunks={:.2}ms ({:.3}ms/chunk), flat_plus_encode_25_chunks={:.2}ms ({total_bytes} bytes), sim_100_ticks={:.2}ms ({:.3}ms/tick), save_{saved_count}_chunks={:.2}ms",
        gen_elapsed.as_secs_f64() * 1000.0,
        gen_elapsed.as_secs_f64() * 1000.0 / 25.0,
        enc_elapsed.as_secs_f64() * 1000.0,
        sim_elapsed.as_secs_f64() * 1000.0,
        sim_elapsed.as_secs_f64() * 1000.0 / 100.0,
        save_elapsed.as_secs_f64() * 1000.0,
    );
}

#[test]
#[ignore = "soak benchmark"]
fn soak_baseline_entities_and_chunks() {
    let provider = Arc::new(synthetic_26_3_test_provider());
    let registries = Arc::new(Version26_3Registries::from_provider(provider, true).unwrap());
    let mut world = WorldState::new_with_registries(None, registries.clone());
    let mut sim = WorldSim::default();
    let mut entities = EntityManager::new();
    for i in 0..100i32 {
        let x = f64::from(i % 10) * 2.0 - 10.0;
        let z = f64::from(i / 10) * 2.0 - 10.0;
        let _ = entities.spawn_mob(1000 + i, MobKind::Zombie, x, 64.0, z);
    }
    let area = SimulationArea::new(2, [(DimensionId::Overworld, 0.0, 0.0)]);
    let t0 = std::time::Instant::now();
    for tick in 1..=200u64 {
        let _ = sim.step_in_area(&mut world, tick, &area);
        let _ = entities.tick_in_area(&mut world, &[], &area);
    }
    let elapsed = t0.elapsed();
    println!(
        "SOAK_BASELINE: 200_ticks_100_mobs={:.2}ms ({:.3}ms/tick)",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0 / 200.0
    );
}
