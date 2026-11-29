# RadByte Idle CPU Investigation (`0.18%` CPU Analysis)

**Test Environment:**
- **OS:** Microsoft Windows NT `10.0.26300.0` (`x86_64`)
- **CPU:** AMD Ryzen 9 9900X3D 12-Core Processor (`24` logical cores)
- **Build Mode:** `--release` (`opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`)
- **Measurement Method:** `System.Diagnostics.Process.TotalProcessorTime` delta over wall time after a 2-second warmup, 0 players connected.

---

## 1. Where the `~0.18% CPU` Reading Comes From

1. **Built-in TUI Monitor (`ConsoleUi` / `ProcessMetricsSampler`):**
   - `RadCore/src/app/console_ui.rs` (`ProcessMetricsSampler::sample`) measures **only the single running service process** (`GetProcessTimes` on Windows, `/proc/self/stat` on Linux).
   - **Calculation:** `(delta_cpu_ns / wall_ns) * 100.0`, sampled every `1.0 s`. **It is NOT normalized by core count** (`100.0%` = 1 full logical thread).
   - **Why TUI mode uses measurable idle CPU:** Before optimization, `ConsoleUi` ran:
     - `accept_handle` polling a non-blocking TCP listener every **`50 ms` (`20 Hz`)** (`std::thread::sleep(50ms)`).
     - `log_handle` waking every **`200 ms` (`5 Hz`)** on UDP `recv_from` timeout, calling `terminal_size()` on every wakeup, and triggering a full ANSI terminal redraw (`st.render`) every `1.0 s` even when nothing changed.
2. **External Panels (Pterodactyl / Pelican / Windows Task Manager):**
   - On a 24-logical-core host or 1-core-normalized panel, Windows `GetProcessTimes` increments in **`15.625 ms` timer quanta**; even ~1.8 ms/s of periodic wakeups (20 TPS tick loop + 200 ms signal poll + TUI redraw) rounds to `~0.18%` on a 1-core graph.

---

## 2. Independent Idle Measurements (`--release`, `--nogui`, 0 Players)

| Service | Configuration | Wall Time | Process CPU Time | Normalized (`24` cores) | 1-Core `%` |
|---|---|---:|---:|---:|---:|
| `rad-server.exe` | `auto-update=false`, no metrics | `10.01 s` | `0.0000 s` | `0.0000%` | `0.0000%` |
| `rad-proxy.exe` | `auto-update=false`, no metrics | `10.01 s` | `0.0000 s` | `0.0000%` | `0.0000%` |
| `rad-limbo.exe` | `auto-update=false`, no metrics | `10.00 s` | `0.0000 s` | `0.0000%` | `0.0000%` |
| `rad-server.exe` | `auto-update=false`, no metrics (30s) | `30.01 s` | `0.0000 s` | `0.0000%` | `0.0000%` |
| `rad-server.exe` | `auto-update=true` (30m), `metrics_bind_addr` on (30s) | `30.00 s` | `0.0000 s` | `0.0000%` | `0.0000%` |

*Note: `0.0000 s` indicates total process CPU over the 10–30 s window was below the Windows `15.625 ms` accounting quantum (`< 0.05%` of 1 core / `< 0.002%` normalized).*

---

## 3. Safe Idle-Wakeup Reductions Applied

Without altering scheduled 20 TPS ticks, `WorldTime`, Radon `dispatch_tick`, autosave, auto-update, or shutdown responsiveness:
1. **`RadCore/src/app/console_ui.rs`:**
   - Reduced `accept_handle` polling from `50 ms` (`20 Hz`) to `250 ms` (`4 Hz`).
   - Reduced `log_handle` socket timeout from `200 ms` (`5 Hz`) to `500 ms` (`2 Hz`), sampling `ProcessMetricsSampler` every 2 ticks (`1.0 s`) and skipping full ANSI `st.render(...)` redraws when `cpu_pct` changed by `< 0.05%` and `ram_mb` changed by `< 0.5 MiB`.
2. **`RadVersions/v26_3/src/lib.rs`:**
   - Reduced `signal_poll` from `200 ms` (`5 Hz`) to `500 ms` (`2 Hz`) for `.radserver.stop` and `has_staged_binary_update()` checks.
3. **`RadVersions/v26_3/src/net/tick.rs`:**
   - Skipped `step_player_portals(&state)` and `furnaces.write().await.tick_in_area_with(&sim_area, ...)` when `sim_area.is_empty()` (0 online players).

All workspace tests (`cargo test --workspace`) and clippy checks (`cargo clippy --workspace --all-targets -- -D warnings`) passed after these changes.
