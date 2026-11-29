# RadByte Performance Baseline (`v0.6.0`)

Measured on Windows (`x86_64`, `--release` with `opt-level = "s"`, `lto = "fat"`).

## 1. Chunk Generation & Packet Encoding (`rad-version-26-3`)
Command:
```sh
cargo test --release -p rad-version-26-3 performance_baseline_chunkgen -- --ignored --nocapture
```
Results:
- **Seeded Overworld chunk generation (5×5 = 25 chunks, seed `42`):** `22.91 ms` total (`0.916 ms/chunk`).
- **Flat chunk generation + `LevelChunkWithLight` serialization (25 chunks):** `6.26 ms` total (`935,700` encoded bytes).

## 2. Service Startup Times (`headless_wire_e2e`)
Measured from process launch to `Done (...)!`:
- `RadProxy`: `0.00s`
- `RadServer`: `0.02s–0.03s`
- `RadLimbo`: `0.03s–0.13s`
