# RadByte Performance Baseline (`v0.6.0`)

**Environment:** Windows (`x86_64`), `--release` (`opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`).

## 1. RadServer Chunk Gen, Serialization, Tick & Save (`rad-version-26-3`)
Command:
```sh
cargo test --release -p rad-version-26-3 performance_baseline_chunkgen -- --ignored --nocapture
```
Measured results (`v0.6.0`):
- **Seeded Overworld chunk generation (5×5 = 25 chunks, seed `42`):** `20.91 ms` total (`0.837 ms/chunk`).
- **Flat chunk generation + `LevelChunkWithLight` serialization (25 chunks):** `5.65 ms` total (`935,700` encoded bytes).
- **World simulation (`WorldSim::step_in_area`, 100 ticks over 5×5 area):** `0.01 ms` total (`0.000 ms/tick` idle baseline).
- **Anvil `.mca` save (`save_dirty_chunks`, 25 dirty chunks):** `38.30 ms` total (`1.532 ms/chunk`) on `v0.6.0`; **`6.78 ms`** total (`0.271 ms/chunk`) on `v0.6.1` after batching region `.mca` writes per region file (down from `41.19 ms` pre-optimization in the same `v0.6.1` run, **6.07× faster**).
- **Entity + world soak (`soak_baseline_entities_and_chunks`, 200 ticks × 100 Zombie mobs over 5×5 active area):** `28.98 ms` total (`0.145 ms/tick`).

## 2. RadProxy Concurrent Status/Ping Throughput (`rad-proxy`)
Command:
```sh
cargo test --release -p rad-proxy performance_baseline_proxy_concurrent_status -- --ignored --nocapture
```
Measured results (`v0.6.0`):
- **50 concurrent status+ping connections (`127.0.0.1`):** `7.15 ms` total (`0.143 ms/conn`).

## 3. Service Startup Times (`headless_wire_e2e`)
Measured from process launch to `Done (...)!`:
- `RadProxy`: `0.00s`
- `RadServer`: `0.02s–0.03s`
- `RadLimbo`: `0.03s–0.13s`
