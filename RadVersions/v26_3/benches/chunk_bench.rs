//! Criterion benches for the hot chunk paths of `rad-version-26-3`.
//!
//! Everything here uses only the public API of this crate (plus the public,
//! `#[doc(hidden)]` synthetic test provider), so no library visibility had
//! to change for benchmarking:
//!
//! - `generate_chunk/*` — flat columns ([`ChunkColumn::flat`], which is what
//!   `WorldState`'s flat generator produces), the seeded vanilla-generator
//!   approximation ([`VanillaOverworldGenerator::generate_chunk`], the path
//!   `WorldState` caches for seeded worlds), and the hand-written seeded
//!   fallback ([`generate_seeded_chunk_with`]).
//! - `to_packet/*` — [`ChunkColumn::to_packet_with_tables_and_neighbors_dim`]
//!   for clean and dirty columns, plus the wire encode of the resulting
//!   `LevelChunkWithLight` packet.
//! - `tick/*` — one `WorldSim::step_in_area` step and one
//!   `EntityManager::tick_in_area` step with 100 zombies (mirrors the
//!   `#[ignore]`d `soak_baseline_entities_and_chunks` test).
//!
//! The datapack-backed generator (`VanillaOverworldGenerator::from_datapack_checked`)
//! is intentionally not benched: it needs a vanilla server jar / extracted
//! datapack fixture that is not available in CI. Bench it locally by pointing
//! `WorldState::with_datapack_path` at a jar and re-running; its per-chunk
//! cost is `generate_chunk` on a datapack-backed generator instance.

use std::cell::Cell;
use std::hint::black_box;
use std::sync::Arc;

use bytes::BytesMut;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use rad_core::codec::encode_packet;
use rad_version_26_3::gameplay::entity::{EntityManager, MobKind};
use rad_version_26_3::registries::{Version26_3Registries, synthetic_26_3_test_provider};
use rad_version_26_3::world::OVERWORLD_SECTIONS;
use rad_version_26_3::world::WorldState;
use rad_version_26_3::world::anvil::{ChunkColumn, LightTables};
use rad_version_26_3::world::sim::{SimulationArea, WorldSim};
use rad_version_26_3::world::vanilla::{VanillaBlockPalette, VanillaOverworldGenerator};
use rad_version_26_3::world::worldgen::{
    DimensionId, GroundCoverPalette, WorldgenPalette, generate_seeded_chunk_with,
};

fn test_registries() -> Arc<Version26_3Registries> {
    Arc::new(
        Version26_3Registries::from_provider(Arc::new(synthetic_26_3_test_provider()), true)
            .expect("synthetic registries"),
    )
}

/// Hand-written palette mirroring the `#[ignore]`d
/// `performance_baseline_chunkgen` test, plus the `ground_cover` field that
/// only exists outside `cfg(test)`.
fn bench_worldgen_palette() -> WorldgenPalette {
    let provider = synthetic_26_3_test_provider();
    WorldgenPalette {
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
        ground_cover: GroundCoverPalette::from_provider(&provider),
        biomes: rad_version_26_3::world::vanilla::biome_ids::BiomeIds::default(),
    }
}

fn bench_generate_chunk(c: &mut Criterion) {
    let mut group = c.benchmark_group("generate_chunk");

    group.bench_function("flat_column", |b| {
        b.iter(|| black_box(ChunkColumn::flat()));
    });

    // Rotate coordinates so repeated iterations do not all hit one chunk.
    let next_coord = Cell::new(0i32);
    let next = move || {
        let n = next_coord.get();
        next_coord.set(n.wrapping_add(1));
        ((n % 8) - 4, ((n / 8) % 8) - 4)
    };

    let generator = VanillaOverworldGenerator::new(42);
    let vanilla_palette = VanillaBlockPalette::default();
    group.bench_function("seeded_vanilla_overworld", |b| {
        b.iter(|| {
            let (cx, cz) = next();
            black_box(generator.generate_chunk(black_box(cx), black_box(cz), &vanilla_palette))
        });
    });

    let palette = bench_worldgen_palette();
    group.bench_function("seeded_worldgen_overworld", |b| {
        b.iter(|| {
            let (cx, cz) = next();
            black_box(generate_seeded_chunk_with(
                42,
                DimensionId::Overworld,
                black_box(cx),
                black_box(cz),
                &palette,
            ))
        });
    });

    group.finish();
}

fn bench_to_packet(c: &mut Criterion) {
    let provider = synthetic_26_3_test_provider();
    let tables = LightTables::from_provider(&provider);

    let clean = ChunkColumn::flat();
    let mut dirty = ChunkColumn::flat();
    // `set_block` marks the column dirty, forcing the full lighting path
    // instead of the clean-column fast path.
    dirty.set_block(8, 64, 8, 1);
    dirty.set_block(0, -64, 0, 1);
    dirty.set_block(15, 319, 15, 1);
    let seeded =
        VanillaOverworldGenerator::new(42).generate_chunk(0, 0, &VanillaBlockPalette::default());

    let mut group = c.benchmark_group("to_packet");

    group.bench_function("clean_flat_column", |b| {
        b.iter(|| {
            black_box(clean.to_packet_with_tables_and_neighbors_dim(
                black_box(0),
                black_box(0),
                &tables,
                [None; 4],
                0..OVERWORLD_SECTIONS,
            ))
        });
    });

    group.bench_function("dirty_flat_column", |b| {
        b.iter(|| {
            black_box(dirty.to_packet_with_tables_and_neighbors_dim(
                black_box(0),
                black_box(0),
                &tables,
                [None; 4],
                0..OVERWORLD_SECTIONS,
            ))
        });
    });

    group.bench_function("seeded_column", |b| {
        b.iter(|| {
            black_box(seeded.to_packet_with_tables_and_neighbors_dim(
                black_box(0),
                black_box(0),
                &tables,
                [None; 4],
                0..OVERWORLD_SECTIONS,
            ))
        });
    });

    // Wire encode of an already-built packet struct.
    let pkt = seeded.to_packet_with_tables_and_neighbors_dim(
        0,
        0,
        &tables,
        [None; 4],
        0..OVERWORLD_SECTIONS,
    );
    let mut probe = BytesMut::new();
    encode_packet(&pkt, &mut probe).unwrap();
    group.throughput(Throughput::Bytes(probe.len() as u64));
    group.bench_function("wire_encode_seeded_packet", |b| {
        let mut out = BytesMut::with_capacity(probe.len());
        b.iter(|| {
            out.clear();
            encode_packet(black_box(&pkt), &mut out).unwrap();
        });
    });

    group.finish();
}

fn bench_tick(c: &mut Criterion) {
    let registries = test_registries();
    let area = SimulationArea::new(2, [(DimensionId::Overworld, 0.0, 0.0)]);

    let mut group = c.benchmark_group("tick");

    group.bench_function("worldsim_step_in_area_idle", |b| {
        let mut world = WorldState::new_with_registries(None, Arc::clone(&registries));
        let mut sim = WorldSim::default();
        let tick = Cell::new(0u64);
        b.iter(|| {
            let cur = tick.get().wrapping_add(1);
            tick.set(cur);
            black_box(sim.step_in_area(&mut world, black_box(cur), &area))
        });
    });

    group.bench_function("entities_tick_in_area_100_zombies", |b| {
        let mut world = WorldState::new_with_registries(None, Arc::clone(&registries));
        let mut entities = EntityManager::new();
        for i in 0..100i32 {
            let x = f64::from(i % 10) * 2.0 - 10.0;
            let z = f64::from(i / 10) * 2.0 - 10.0;
            entities.spawn_mob(1000 + i, MobKind::Zombie, x, 64.0, z);
        }
        b.iter(|| black_box(entities.tick_in_area(&mut world, &[], &area)));
    });

    group.finish();
}

criterion_group!(benches, bench_generate_chunk, bench_to_packet, bench_tick);
criterion_main!(benches);
