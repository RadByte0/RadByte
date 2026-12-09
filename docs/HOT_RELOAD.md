# RadByte ABI v6 Hot-Reload Architecture & Benchmark

## Architecture
- **Hosts (`RadServer`, `RadProxy`, `RadLimbo`)**: Pure byte-stream I/O (TCP sockets, encryption, compression, and 256 MiB host-owned state blob store).
- **Logic Modules (`cdylib`, ABI v6)**: Synchronous `LogicVTable` (`on_load`, `on_unload`, `tick`, `on_session_joined`, `on_play_frame`, `on_session_left`, `save_state`, `restore_state`) with zero Tokio channels or async runtime calls.
- **Tick-Boundary Cutover**: `tick N` finishes -> `old_dll.save_state(&host)` -> `new_dll.restore_state(&host)` -> `tick N+1` runs on `new_dll`.

## Release-Mode Benchmark (`cargo test --release`)
- **Test**: `abi::boundary_tests::release_hot_swap_continuity_under_2ms`
  (the strict `2 ms` budget applies in release builds; debug/CI runs use a `25 ms`
  bound, overridable with `RADBYTE_HOT_SWAP_BUDGET_US`)
- **Workload**: 1 connected `Play`-state session streaming 20Hz `MovePlayerPos` / `SetCarriedItem` packets across a mid-stream `v26_3` `save_state` -> `restore_state` swap with 25 loaded chunks.
- **Disconnects**: `0`
- **Dropped / Reordered Packets**: `0`
- **Measured Tick-Boundary Swap Pause (`v26_3`)**: `223 µs` (`0.223 ms`, using raw uncompressed section arrays in `save_chunk_checkpoint` / `restore_chunk_checkpoint`; down from `8.523 ms` with Anvil zlib).
- **Measured Tick-Boundary Swap Pause (`rad_core::limbo_logic`)**: `20 µs` (`0.020 ms`, `limbo_logic::tests::release_limbo_hot_swap_continuity_under_2ms`, 0 disconnects).
- **Measured Tick-Boundary Swap Pause (`rad_core::proxy_logic`)**: `38 µs` (`0.038 ms`, `proxy_logic::tests::release_proxy_hot_swap_continuity_under_2ms`, 0 disconnects).
