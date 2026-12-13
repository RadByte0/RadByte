# RadByte Performance Baseline

> **Status:** rewritten for Phase 0 (items 0.1–0.3, 0.5) of
> `docs/plans/SECURITY_AND_PERFORMANCE_PLAN.md`. Formal baseline numbers are
> the Criterion JSON artifacts produced by `.github/workflows/bench.yml`
> (see [Running the benches](#running-the-benches)); the smoke table at the
> bottom is a local 10-sample sanity run, **not** a formal baseline.

## Current release profile

All numbers in this document refer to the workspace release profile in the
root `Cargo.toml` (`[profile.release]`, lines 51–56):

| Setting         | Value       |
| --------------- | ----------- |
| `opt-level`     | `3`         |
| `lto`           | `"thin"`    |
| `codegen-units` | `1`         |
| `panic`         | `"unwind"`  |
| `strip`         | `"symbols"` |

`panic = "unwind"` is load-bearing: RadON plugin isolation and the FFI
boundary rely on `catch_unwind`, so it must not be changed to `"abort"`.

`cargo bench` uses Cargo's `bench` profile, which inherits these release
settings (optimizations on, debug assertions off).

## What happened to the old `v0.6.0` numbers

The previous version of this document quoted measurements from `v0.6.0`
under a different profile (`opt-level = "s"`, `lto = "fat"`,
`panic = "abort"`) and a much older codebase. Those numbers are
**incomparable** with current results and have been removed. The
`#[ignore]`d instrumentation tests they were measured with
(`performance_baseline_chunkgen`, `soak_baseline_entities_and_chunks` in
`RadVersions/v26_3`, `performance_baseline_proxy_concurrent_status` in
`RadProxy`) still exist as smoke/soak checks, but they are not the baseline:
the baseline is the Criterion suite below.

## Running the benches

Full run (Criterion defaults: 100 samples per bench):

```sh
cargo bench -p rad-version-26-3 --bench chunk_bench
cargo bench -p rad-core --bench protocol_bench
cargo bench -p rad-proxy --bench proxy_hot_path
```

Quick smoke run (10 samples, 2 s measurement — what CI does):

```sh
cargo bench -p rad-core --bench protocol_bench -- --warm-up-time 1 --measurement-time 2 --sample-size 10
cargo bench -p rad-version-26-3 --bench chunk_bench -- --warm-up-time 1 --measurement-time 2 --sample-size 10
```

Raw Criterion results (including `new/estimates.json` per bench) land in
`target/criterion/`. The `bench.yml` workflow (pinned toolchain `1.100`,
same as `ci.yml`) compiles all workspace benches on every pull request,
runs the RadCore smoke suite, and uploads `target/criterion` as the
`criterion-results-<sha>` artifact (30-day retention). To compare two
runs locally, save a named baseline before a change and compare against it
afterwards:

```sh
cargo bench -p rad-version-26-3 --bench chunk_bench -- --save-baseline before
# ... make the change ...
cargo bench -p rad-version-26-3 --bench chunk_bench -- --baseline before
```

## What each bench measures

### `rad-version-26-3` — `benches/chunk_bench.rs`

Uses only the crate's public API plus the public synthetic test provider
(`registries::synthetic_26_3_test_provider`), so no library visibility was
changed for benchmarking.

| Group / bench | Measures |
| --- | --- |
| `generate_chunk/flat_column` | `ChunkColumn::flat()` construction — the column the flat generator produces. |
| `generate_chunk/seeded_vanilla_overworld` | `VanillaOverworldGenerator::generate_chunk` (seed 42, `VanillaBlockPalette::default()`) — the seeded path `WorldState` caches. Coordinates rotate so iterations do not all hit one chunk. |
| `generate_chunk/seeded_worldgen_overworld` | `generate_seeded_chunk_with` fallback generator with a hand-written palette mirroring the old ignored baseline test. |
| `to_packet/clean_flat_column` | `ChunkColumn::to_packet_with_tables_and_neighbors_dim` on a clean flat column (lighting fast path). |
| `to_packet/dirty_flat_column` | Same conversion on a dirty column (full lighting recompute). |
| `to_packet/seeded_column` | Same conversion on a generated seeded column. |
| `to_packet/wire_encode_seeded_packet` | `rad_core::codec::encode_packet` wire encoding of the resulting `LevelChunkWithLight`. |
| `tick/worldsim_step_in_area_idle` | One `WorldSim::step_in_area` tick in a radius-2 area with no scheduled work. |
| `tick/entities_tick_in_area_100_zombies` | One `EntityManager::tick_in_area` tick with 100 zombies (mirrors the old soak test). |

Not benched: the **datapack-backed** generator
(`VanillaOverworldGenerator::from_datapack_checked`). It needs a vanilla
server jar / extracted datapack fixture that is not available in CI; bench
it locally by pointing `WorldState::with_datapack_path` at a jar.

### `rad-core` — `benches/protocol_bench.rs` (existing + new `peek_raw_frame` group)

Existing groups (unchanged): `varint`, `codec` (frame encode/decode,
compressed encode/decode), `crypto` (AES-CFB8), `forwarding` (Velocity
HMAC sign/verify).

New group — the pure functions `RadProxy`'s play forwarding calls on every
frame to decide whether inspection is needed:

| Bench | Measures |
| --- | --- |
| `peek_raw_frame/id_uncompressed` | `peek_raw_frame_id` on an uncompressed frame. |
| `peek_raw_frame/id_compressed_1kb` | `peek_raw_frame_id` on a 1 KiB compressed frame (only the zlib prefix is inflated). |
| `peek_raw_frame/id_compressed_below_threshold` | `peek_raw_frame_id` on a below-threshold frame (`data_len == 0` path, no inflation). |
| `peek_raw_frame/prefix16_compressed_1kb` | `peek_raw_frame_prefix(..., 16)` on a compressed 1 KiB frame. |
| `peek_raw_frame/prefix512_compressed_1kb` | `peek_raw_frame_prefix(..., 512)` on a compressed 1 KiB frame. |
| `peek_raw_frame/prefix16_uncompressed` | `peek_raw_frame_prefix(..., 16)` on an uncompressed frame. |

### `rad-proxy` — `benches/proxy_hot_path.rs`

`rad-proxy` is a binary crate: its modules are private to `main.rs`, so a
bench target cannot import the proxy itself. This bench therefore measures
the same `rad-core` peek functions the proxy hot path is built from
(`proxy/play.rs` uses prefix sizes 16/40/256/512), without any network or
async runtime: `proxy_peek/id_*` and `proxy_peek/prefix{16,40,256,512}_compressed_1kb`,
`prefix16_uncompressed_small`. A true end-to-end proxy play bench
(move/chat/plugin forwarding over loopback TCP, compression/encryption on
and off) needs a lib target extracted from the binary crate — tracked as a
Phase 8 follow-up (plan item 0.2). The existing
`examples/status_load_bench.rs` load example is unchanged.

## Local smoke results (2026-12-13, not a formal baseline)

Machine: AMD Ryzen 9 9900X3D (Windows, `x86_64`), rustc 1.100.1.
Commands: the smoke commands above (`--sample-size 10 --measurement-time 2
--warm-up-time 1`), Criterion median estimates. Treat these as order-of-
magnitude sanity values from a shared dev machine; use the CI artifacts
for regression comparisons.

| Bench | Median |
| --- | --- |
| `generate_chunk/flat_column` | ~113 ns |
| `generate_chunk/seeded_vanilla_overworld` | ~141 ms |
| `generate_chunk/seeded_worldgen_overworld` | ~795 µs |
| `to_packet/clean_flat_column` | ~179 µs |
| `to_packet/dirty_flat_column` | ~216 µs |
| `to_packet/seeded_column` | ~478 µs |
| `to_packet/wire_encode_seeded_packet` | ~4.1 µs |
| `tick/worldsim_step_in_area_idle` | ~12 ns |
| `tick/entities_tick_in_area_100_zombies` | ~78 µs |
| `peek_raw_frame/id_uncompressed` | ~6 ns |
| `peek_raw_frame/id_compressed_1kb` | ~1.2 µs |
| `peek_raw_frame/prefix512_compressed_1kb` | ~1.6 µs |

The seeded vanilla generator at ~141 ms/chunk stands out against the
~0.8 ms fallback generator; that gap is a known starting point for the
worldgen performance work (Phase 8), now measurable per-change via the
`generate_chunk` group.
