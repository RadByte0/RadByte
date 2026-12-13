//! Shared `wasmtime` host scaffolding for WASM radons (proxy + server).
//!
//! This module is the single source of truth for the sandbox limits and the
//! guest-memory helpers that both hosts (`RadProxy`, `RadVersions/v26_3`)
//! previously duplicated. Each crate still registers its own host functions
//! on top of the shared limits/helpers, because the two host surfaces differ
//! (proxy: host/username/ip/config/deny; server: username/config/chat/
//! broadcast/teleport/set_block).
//!
//! ## Execution limits: fuel + epoch deadlines
//! Guests run under wasmtime 50 (`cranelift` + `runtime` features only; there
//! is no separate `fuel` crate feature in wasmtime 50 — fuel is core once
//! [`wasmtime::Config::consume_fuel`] is enabled):
//!
//! - **Fuel** (deterministic hard bound): [`prepare_hook_store`] pours
//!   `WasmLimits::fuel_per_hook` into every per-hook store before
//!   instantiation, exactly as the old wasmi hosts called `Store::set_fuel`.
//! - **Epoch deadline** (wall-clock bound): the engine is built with
//!   `epoch_interruption(true)`, a process-wide ticker thread (started once
//!   via [`std::sync::OnceLock`]) increments the epoch of every registered
//!   engine every [`EPOCH_TICK`] (`10ms`), and each hook store gets
//!   `set_epoch_deadline(epoch_ticks_for(wall_clock))` before instantiation.
//!   Wasmtime 50's `Store::set_epoch_deadline` takes *ticks beyond the
//!   current epoch* (the raw `current_epoch` accessor is `pub(crate)`), so
//!   the relative form is the public API equivalent of
//!   `current_epoch + ticks_for(wall_clock_ms)`. Proxy hooks get a `100ms`
//!   budget (10 ticks), server tick hooks `50ms` (5 ticks).
//!
//! The previous *cooperative* wall-clock checks (host functions comparing
//! `Instant` deadlines and dropping/`-1`-returning/trapping) are **removed**
//! from both hosts: epoch interruption now stops guest code itself —
//! including the `start` section during instantiation and tight loops that
//! never call host functions — which the cooperative checks never covered.
//! Host functions here are non-blocking Rust calls, so nothing can hide
//! inside them beyond host-side string copies. An expired deadline traps
//! the guest (`wasm trap: interrupt` in wasmtime 50), which flows through
//! the same fail-open/fail-closed hook handling as fuel exhaustion and
//! guest traps. [`wall_clock_deadline_exceeded`] and
//! [`WasmLimits::deadline`] are retained as public helpers for compatibility
//! but are no longer load-bearing in either host.
//!
//! ## Memory limits
//! [`WasmResourceLimiter`] implements wasmtime's `ResourceLimiter` trait
//! (wasmtime 50 still ships a `StoreLimits` convenience type, but the hosts
//! use this shared struct so the caps live in one place): initial memory
//! and `memory.grow` are capped so a guest's linear memory never exceeds
//! `WasmLimits::max_memory_bytes` (`16 MiB`), tracking the *total* across
//! growth operations (with multi-memory disabled at engine level there is a
//! single guest memory per instance anyway); tables are capped at
//! `10_000` elements; instance/table/memory counts at `4`/`4`/`2`. A module
//! declaring an over-cap initial memory fails instantiation, as before.
//!
//! ## Instance pooling decision (plan item 8.18)
//! Stores/instances are deliberately **not** pooled. Both hosts cache the
//! compiled `wasmtime::Module`, the `wasmtime::Engine`, and the
//! `wasmtime::Linker` once at load (the expensive compile/link steps), and
//! create a fresh `Store` + `Instance` per hook call. Pooling a store across
//! calls would leak guest globals/memory between hooks — the current
//! fresh-store semantics give every hook a pristine guest, and the guest
//! `start` section runs per hook as guests expect (wasmtime's
//! `Linker::instantiate` executes the start section like wasmi's former
//! `InstancePre::start`). `Store::new` is cheap relative to instantiation;
//! the linker/module caching above is the accepted reuse win. `TypedFunc`
//! values cannot be cached across calls because they borrow the per-call
//! `Store`.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use wasmtime::{Caller, Config, Engine, EngineWeak, Extern, ResourceLimiter, Store};

/// Maximum `.wasm` file size accepted by the loaders (`32 MiB`).
pub const MAX_WASM_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum bytes read from guest memory by a single host-function call.
pub const MAX_GUEST_STRING_BYTES: usize = 4096;
/// Environment variable that enables fail-closed hook errors globally.
pub const FAIL_CLOSED_ENV_VAR: &str = "RADBYTE_RADON_FAIL_CLOSED";
/// Wall-clock budget for a single proxy hook invocation.
pub const PROXY_HOOK_WALL_CLOCK: Duration = Duration::from_millis(100);
/// Wall-clock budget for a single server hook invocation (tick hooks share
/// the 20 TPS tick, hence the tighter budget).
pub const SERVER_HOOK_WALL_CLOCK: Duration = Duration::from_millis(50);
/// Period of the global epoch ticker thread.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);
/// Maximum table elements a single guest instance may allocate.
pub const MAX_TABLE_ELEMENTS: usize = 10_000;
/// Maximum guest instances per store (historical wasmi `StoreLimits` value).
pub const MAX_INSTANCES: usize = 4;
/// Maximum guest tables per store (historical wasmi `StoreLimits` value).
pub const MAX_TABLES: usize = 4;
/// Maximum guest linear memories per store (historical value; multi-memory
/// modules are rejected at compile time by [`WasmLimits::engine_config`]).
pub const MAX_MEMORIES: usize = 2;

/// Sandbox limits for WASM radon guests: fuel per hook, memory cap, and the
/// wall-clock (epoch deadline) budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WasmLimits {
    /// Maximum fuel units a single hook invocation may consume.
    pub fuel_per_hook: u64,
    /// Maximum linear memory a single guest instance may allocate.
    pub max_memory_bytes: usize,
    /// Wall-clock budget for a single hook invocation, enforced as an epoch
    /// deadline (see the module docs); `0` means "already expired".
    pub wall_clock: Duration,
}

impl WasmLimits {
    /// Fuel budget shared by proxy and server hooks (historical value).
    pub const DEFAULT_FUEL_PER_HOOK: u64 = 100_000;
    /// Memory cap shared by proxy and server guests (`16 MiB`).
    pub const DEFAULT_MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024;

    /// Builds limits from explicit parts.
    #[must_use]
    pub const fn new(fuel_per_hook: u64, max_memory_bytes: usize, wall_clock: Duration) -> Self {
        Self {
            fuel_per_hook,
            max_memory_bytes,
            wall_clock,
        }
    }

    /// Limits for proxy hooks (`100ms` wall-clock budget).
    #[must_use]
    pub const fn proxy() -> Self {
        Self::new(
            Self::DEFAULT_FUEL_PER_HOOK,
            Self::DEFAULT_MAX_MEMORY_BYTES,
            PROXY_HOOK_WALL_CLOCK,
        )
    }

    /// Limits for server hooks (`50ms` wall-clock budget).
    #[must_use]
    pub const fn server() -> Self {
        Self::new(
            Self::DEFAULT_FUEL_PER_HOOK,
            Self::DEFAULT_MAX_MEMORY_BYTES,
            SERVER_HOOK_WALL_CLOCK,
        )
    }

    /// Resource limiter for a guest store (memory/tables/instances caps
    /// shared by both hosts; replaces the former wasmi `StoreLimits`).
    #[must_use]
    pub fn resource_limiter(&self) -> WasmResourceLimiter {
        WasmResourceLimiter {
            max_memory_bytes: self.max_memory_bytes,
            max_table_elements: MAX_TABLE_ELEMENTS,
            max_instances: MAX_INSTANCES,
            max_tables: MAX_TABLES,
            max_memories: MAX_MEMORIES,
            total_memory_bytes: 0,
        }
    }

    /// Engine [`Config`] with fuel consumption and epoch interruption
    /// enabled and extra Wasm proposals disabled (plan item 3.4).
    ///
    /// Disabled: multi-memory, memory64, tail-call and extended-const —
    /// plain wasm32 radon guests need none of them. The features modern
    /// rustc emits by default for `wasm32-unknown-unknown` (bulk memory,
    /// reference types, sign-extension, saturating float-to-int,
    /// multi-value, mutable globals) are kept at wasmtime's defaults —
    /// disabling them would reject ordinary compiled guests. The threads
    /// proposal needs no toggle here: the `threads` wasmtime crate feature
    /// is not enabled, so `Config::wasm_threads` does not exist and shared
    /// memories/atomics are unavailable.
    #[must_use]
    pub fn engine_config(&self) -> Config {
        let mut cfg = Config::default();
        cfg.consume_fuel(true);
        cfg.epoch_interruption(true);
        cfg.wasm_multi_memory(false);
        cfg.wasm_memory64(false);
        cfg.wasm_tail_call(false);
        cfg.wasm_extended_const(false);
        cfg.wasm_multi_value(true);
        cfg.wasm_bulk_memory(true);
        cfg
    }

    /// Builds an [`Engine`] from [`Self::engine_config`] and registers it
    /// with the global epoch ticker (call once per engine; this is the
    /// constructor both hosts use).
    ///
    /// # Errors
    /// Returns the wasmtime error if the config combination is invalid.
    pub fn engine(&self) -> Result<Engine, wasmtime::Error> {
        let engine = Engine::new(&self.engine_config())?;
        register_epoch_engine(&engine);
        Ok(engine)
    }

    /// Wall-clock deadline for a hook starting now. Retained for
    /// compatibility; hosts enforce the budget via epoch deadlines
    /// ([`prepare_hook_store`]), not this `Instant`.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        Instant::now() + self.wall_clock
    }
}

/// Wasmtime [`ResourceLimiter`] enforcing [`WasmLimits`] caps for one guest
/// store. Held inside each host's per-invocation state and handed to
/// `Store::limiter` by the hosts.
#[derive(Clone, Debug)]
pub struct WasmResourceLimiter {
    max_memory_bytes: usize,
    max_table_elements: usize,
    max_instances: usize,
    max_tables: usize,
    max_memories: usize,
    /// Total linear-memory bytes currently accounted for (initial memory
    /// plus successful growths). With multi-memory disabled there is a
    /// single accounted memory; growth failures leave the counter
    /// conservative (never under-counts afterwards).
    total_memory_bytes: usize,
}

impl ResourceLimiter for WasmResourceLimiter {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, wasmtime::Error> {
        if maximum.is_some_and(|max| desired > max) {
            return Ok(false);
        }
        // Total after this growth: swap this memory's `current` contribution
        // for `desired` (covers initial allocation, where current == 0).
        let new_total = self
            .total_memory_bytes
            .saturating_sub(current)
            .saturating_add(desired);
        if desired > self.max_memory_bytes || new_total > self.max_memory_bytes {
            return Ok(false);
        }
        self.total_memory_bytes = new_total;
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, wasmtime::Error> {
        Ok(desired <= self.max_table_elements && maximum.is_none_or(|max| desired <= max))
    }

    fn instances(&self) -> usize {
        self.max_instances
    }

    fn tables(&self) -> usize {
        self.max_tables
    }

    fn memories(&self) -> usize {
        self.max_memories
    }
}

/// Weak handles to every engine registered with the epoch ticker.
static EPOCH_ENGINES: OnceLock<Mutex<Vec<EngineWeak>>> = OnceLock::new();
/// Guards one-time spawn of the ticker thread.
static EPOCH_TICKER_STARTED: OnceLock<()> = OnceLock::new();

/// Registers `engine` with the global epoch ticker, starting the ticker
/// thread on first use. Call **once per engine** (duplicates would advance
/// that engine's epoch multiple times per tick); [`WasmLimits::engine`]
/// does this for you. Dead engines are pruned on each tick via
/// [`EngineWeak`] upgrade failure.
pub fn register_epoch_engine(engine: &Engine) {
    EPOCH_TICKER_STARTED.get_or_init(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(EPOCH_TICK);
                tick_registered_engines();
            }
        });
    });
    epoch_engines_lock().push(engine.weak());
}

fn epoch_engines_lock() -> std::sync::MutexGuard<'static, Vec<EngineWeak>> {
    EPOCH_ENGINES
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn tick_registered_engines() {
    let mut engines = epoch_engines_lock();
    engines.retain(|weak| match weak.upgrade() {
        Some(engine) => {
            engine.increment_epoch();
            true
        }
        None => false,
    });
}

/// Converts a wall-clock budget into epoch ticks beyond the current epoch
/// (ceil-divided by [`EPOCH_TICK`], minimum 1 for a non-zero budget, 0 for
/// an already-expired budget).
#[must_use]
pub fn epoch_ticks_for(wall_clock: Duration) -> u64 {
    if wall_clock.is_zero() {
        return 0;
    }
    let tick_ns = EPOCH_TICK.as_nanos();
    let ticks = wall_clock.as_nanos().div_ceil(tick_ns);
    u64::try_from(ticks).unwrap_or(u64::MAX).max(1)
}

/// Arms a freshly created hook store: pours the fuel budget and sets the
/// epoch deadline (trapping on expiry) from `limits`. Call before
/// instantiation so the guest `start` section is bounded too.
///
/// # Errors
/// Returns the wasmtime error if fuel consumption is not enabled on the
/// store's engine.
pub fn prepare_hook_store<T>(
    store: &mut Store<T>,
    limits: &WasmLimits,
) -> Result<(), wasmtime::Error>
where
    T: 'static,
{
    store.set_fuel(limits.fuel_per_hook)?;
    store.epoch_deadline_trap();
    store.set_epoch_deadline(epoch_ticks_for(limits.wall_clock));
    Ok(())
}

/// Whether a cooperative wall-clock deadline has passed. Retained for
/// compatibility with the former wasmi-era hosts; enforcement now happens
/// via epoch deadlines (see the module docs).
#[must_use]
pub fn wall_clock_deadline_exceeded(deadline: Instant) -> bool {
    Instant::now() >= deadline
}

/// Extracts the raw value of a top-level `key = value` line from a
/// `radonfigs/<name>.toml` string, stripping `#` comments and surrounding
/// quotes. Radonfig strings are otherwise opaque to the host (forwarded to
/// the guest), so host-side opt-ins (`fail_closed_hooks`, ...) are parsed
/// with this deliberately small line scan instead of an ABI schema change.
#[must_use]
pub fn config_line_value(config: &str, key: &str) -> Option<String> {
    config.lines().find_map(|line| {
        let line = line.split('#').next().unwrap_or("").trim();
        let (k, value) = line.split_once('=')?;
        (k.trim() == key).then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// Whether a radonfig string opts this radon into fail-closed hooks via
/// `fail_closed_hooks = true` (`fail_closed = true` accepted as an alias).
#[must_use]
pub fn config_requests_fail_closed(config: &str) -> bool {
    ["fail_closed_hooks", "fail_closed"].iter().any(|key| {
        matches!(
            config_line_value(config, key).as_deref(),
            Some(v) if v.eq_ignore_ascii_case("true") || v == "1"
        )
    })
}

/// Whether [`FAIL_CLOSED_ENV_VAR`] enables fail-closed hooks globally.
#[must_use]
pub fn env_requests_fail_closed() -> bool {
    matches!(
        std::env::var(FAIL_CLOSED_ENV_VAR).as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE")
    )
}

/// Fail-closed is opt-in per radon (its radonfig key) or globally (the env
/// var); the default remains fail-open for backwards compatibility.
#[must_use]
pub fn radon_fail_closed(config: &str) -> bool {
    config_requests_fail_closed(config) || env_requests_fail_closed()
}

/// Reads up to `max_len` bytes from the guest `"memory"` export at `ptr`.
/// Negative `ptr`/`len` yield `None`; over-long reads are clamped to
/// `max_len` (the shared normalisation of the former per-host helpers).
pub fn read_guest_bytes<T>(
    caller: &mut Caller<'_, T>,
    ptr: i32,
    len: i32,
    max_len: usize,
) -> Option<Vec<u8>> {
    let offset = usize::try_from(ptr).ok()?;
    let byte_len = usize::try_from(len).ok()?.min(max_len);
    let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
        return None;
    };
    let mut buf = vec![0u8; byte_len];
    mem.read(&*caller, offset, &mut buf).ok()?;
    Some(buf)
}

/// Writes `bytes` into the guest `"memory"` export at `ptr`, truncated to
/// `max_len`. Returns the number of bytes written, or `-1` on any error
/// (negative arguments, missing memory export, out-of-bounds write).
pub fn write_guest_bytes<T>(
    caller: &mut Caller<'_, T>,
    ptr: i32,
    max_len: i32,
    bytes: &[u8],
) -> i32 {
    let Ok(offset) = usize::try_from(ptr) else {
        return -1;
    };
    let Ok(cap) = usize::try_from(max_len) else {
        return -1;
    };
    let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
        return -1;
    };
    let write_len = bytes.len().min(cap);
    if mem
        .write(&mut *caller, offset, &bytes[..write_len])
        .is_err()
    {
        return -1;
    }
    i32::try_from(write_len).unwrap_or(0)
}

/// Reads a UTF-8 string from guest memory, clamped to
/// [`MAX_GUEST_STRING_BYTES`].
pub fn read_guest_str<T>(caller: &mut Caller<'_, T>, ptr: i32, len: i32) -> Option<String> {
    let bytes = read_guest_bytes(caller, ptr, len, MAX_GUEST_STRING_BYTES)?;
    String::from_utf8(bytes).ok()
}

/// Writes a UTF-8 string into guest memory; see [`write_guest_bytes`].
pub fn write_guest_str<T>(caller: &mut Caller<'_, T>, ptr: i32, max_len: i32, s: &str) -> i32 {
    write_guest_bytes(caller, ptr, max_len, s.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmtime::{Linker, Module, Store};

    #[test]
    fn shared_limits_match_historical_constants() {
        let proxy = WasmLimits::proxy();
        assert_eq!(proxy.fuel_per_hook, 100_000);
        assert_eq!(proxy.max_memory_bytes, 16 * 1024 * 1024);
        assert_eq!(proxy.wall_clock, Duration::from_millis(100));
        let server = WasmLimits::server();
        assert_eq!(server.fuel_per_hook, proxy.fuel_per_hook);
        assert_eq!(server.max_memory_bytes, proxy.max_memory_bytes);
        assert_eq!(server.wall_clock, Duration::from_millis(50));
        assert_eq!(MAX_WASM_FILE_BYTES, 32 * 1024 * 1024);
        assert_eq!(MAX_GUEST_STRING_BYTES, 4096);
    }

    #[test]
    fn fail_closed_config_parsing() {
        assert!(config_requests_fail_closed("fail_closed_hooks = true"));
        assert!(config_requests_fail_closed("fail_closed = true\n"));
        assert!(config_requests_fail_closed(
            "greeting = \"hi\"\nfail_closed_hooks=true # enforce"
        ));
        assert!(!config_requests_fail_closed("fail_closed_hooks = false"));
        assert!(!config_requests_fail_closed("# fail_closed_hooks = true"));
        assert!(!config_requests_fail_closed("other_key = true"));
        assert!(!config_requests_fail_closed(""));
    }

    #[test]
    fn config_line_value_extracts_capabilities_list() {
        assert_eq!(
            config_line_value(
                "capabilities = [\"chat\", \"teleport\"] # note",
                "capabilities"
            )
            .as_deref(),
            Some("[\"chat\", \"teleport\"]")
        );
        assert_eq!(config_line_value("x = 1", "capabilities"), None);
        assert_eq!(
            config_line_value("capabilities = []", "capabilities").as_deref(),
            Some("[]")
        );
    }

    #[test]
    fn engine_config_rejects_multi_memory_and_memory64_modules() {
        let engine = WasmLimits::server().engine().unwrap();
        // Two memories (multi-memory proposal, disabled in engine_config).
        let mut multi = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        multi.extend_from_slice(&[5, 5, 2, 0, 1, 0, 1]);
        assert!(
            Module::new(&engine, &multi).is_err(),
            "multi-memory module must be rejected"
        );
        // Memory64 (limits flag 0x04, disabled in engine_config).
        let mut mem64 = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        mem64.extend_from_slice(&[5, 3, 1, 4, 1]);
        assert!(
            Module::new(&engine, &mem64).is_err(),
            "memory64 module must be rejected"
        );
        // A plain single-memory MVP module still compiles (rustc defaults
        // such as bulk memory / reference types stay enabled).
        let mut plain = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        plain.extend_from_slice(&[5, 3, 1, 0, 1]);
        assert!(Module::new(&engine, &plain).is_ok());
    }

    #[test]
    fn wall_clock_deadline_check() {
        assert!(wall_clock_deadline_exceeded(
            Instant::now() - Duration::from_millis(1)
        ));
        assert!(!wall_clock_deadline_exceeded(
            Instant::now() + Duration::from_secs(60)
        ));
        assert!(!wall_clock_deadline_exceeded(
            WasmLimits::proxy().deadline()
        ));
    }

    #[test]
    fn epoch_ticks_conversion() {
        assert_eq!(epoch_ticks_for(Duration::ZERO), 0);
        assert_eq!(epoch_ticks_for(Duration::from_millis(1)), 1);
        assert_eq!(epoch_ticks_for(Duration::from_millis(10)), 1);
        assert_eq!(epoch_ticks_for(Duration::from_millis(11)), 2);
        assert_eq!(epoch_ticks_for(PROXY_HOOK_WALL_CLOCK), 10);
        assert_eq!(epoch_ticks_for(SERVER_HOOK_WALL_CLOCK), 5);
    }

    #[test]
    fn resource_limiter_enforces_memory_and_table_caps() {
        let mut limiter = WasmLimits::proxy().resource_limiter();
        let page = 64 * 1024;
        // Initial allocation within the cap.
        assert!(limiter.memory_growing(0, page, None).unwrap());
        // Growth up to exactly 16 MiB allowed, beyond rejected.
        assert!(
            limiter
                .memory_growing(page, 16 * 1024 * 1024, None)
                .unwrap()
        );
        assert!(
            !limiter
                .memory_growing(16 * 1024 * 1024, 16 * 1024 * 1024 + page, None)
                .unwrap()
        );
        // A fresh over-cap initial allocation is rejected (instantiation
        // of a 300-page module fails through this path).
        let mut fresh = WasmLimits::proxy().resource_limiter();
        assert!(!fresh.memory_growing(0, 300 * page, None).unwrap());
        // Table cap.
        assert!(
            limiter
                .table_growing(MAX_TABLE_ELEMENTS - 1, MAX_TABLE_ELEMENTS, None)
                .unwrap()
        );
        assert!(
            !limiter
                .table_growing(MAX_TABLE_ELEMENTS, MAX_TABLE_ELEMENTS + 1, None)
                .unwrap()
        );
        // Count caps match the historical values.
        assert_eq!(limiter.instances(), 4);
        assert_eq!(limiter.tables(), 4);
        assert_eq!(limiter.memories(), 2);
    }

    /// Module importing `radbyte.write_echo(i32, i32) -> i32` and
    /// `radbyte.read_echo(i32, i32) -> i32`, exporting memory (`"hi"` at 0)
    /// and `run(i32) -> i32` = write_echo(32, 32) + read_echo(0, 2).
    fn echo_test_wasm() -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut push_sec = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        // Types: 0: (i32,i32)->i32, 1: (i32)->i32
        push_sec(
            1,
            &[2, 0x60, 2, 0x7F, 0x7F, 1, 0x7F, 0x60, 1, 0x7F, 1, 0x7F],
        );
        let mut imp = vec![2, 7];
        imp.extend_from_slice(b"radbyte");
        imp.push(10);
        imp.extend_from_slice(b"write_echo");
        imp.extend_from_slice(&[0x00, 0x00]);
        imp.push(7);
        imp.extend_from_slice(b"radbyte");
        imp.push(9);
        imp.extend_from_slice(b"read_echo");
        imp.extend_from_slice(&[0x00, 0x00]);
        push_sec(2, &imp);
        push_sec(3, &[1, 1]);
        push_sec(5, &[1, 0, 1]);
        let mut exp = vec![2, 6];
        exp.extend_from_slice(b"memory");
        exp.extend_from_slice(&[0x02, 0x00, 3]);
        exp.extend_from_slice(b"run");
        exp.extend_from_slice(&[0x00, 0x02]);
        push_sec(7, &exp);
        // body: i32.const 32; i32.const 32; call 0; i32.const 0; i32.const 2; call 1; i32.add; end
        // (32, not 64: a bare SLEB128 byte >= 0x40 would decode negative.)
        push_sec(
            10,
            &[
                1, 15, 0, 0x41, 32, 0x41, 32, 0x10, 0, 0x41, 0, 0x41, 2, 0x10, 1, 0x6A, 0x0B,
            ],
        );
        push_sec(11, &[1, 0, 0x41, 0, 0x0B, 2, b'h', b'i']);
        out
    }

    #[test]
    fn guest_memory_read_write_helpers_round_trip() {
        let limits = WasmLimits::proxy();
        let engine = limits.engine().unwrap();
        let module = Module::new(&engine, echo_test_wasm()).unwrap();
        let mut linker = Linker::<WasmResourceLimiter>::new(&engine);
        linker
            .func_wrap(
                "radbyte",
                "write_echo",
                |mut caller: Caller<'_, WasmResourceLimiter>, ptr: i32, max_len: i32| -> i32 {
                    write_guest_str(&mut caller, ptr, max_len, "radbyte")
                },
            )
            .unwrap();
        linker
            .func_wrap(
                "radbyte",
                "read_echo",
                |mut caller: Caller<'_, WasmResourceLimiter>, ptr: i32, len: i32| -> i32 {
                    match read_guest_str(&mut caller, ptr, len).as_deref() {
                        Some("hi") => 2,
                        _ => -1,
                    }
                },
            )
            .unwrap();

        // The limiter itself is the store data here (`Store::limiter`
        // closure returns it), mirroring how the hosts store it in their
        // per-hook state structs.
        let mut store = Store::new(&engine, limits.resource_limiter());
        store.limiter(|state| state);
        prepare_hook_store(&mut store, &limits).unwrap();
        let instance = linker.instantiate(&mut store, &module).unwrap();
        let run = instance
            .get_typed_func::<i32, i32>(&mut store, "run")
            .unwrap();
        assert_eq!(run.call(&mut store, 0).unwrap(), 7 + 2);

        let mem = instance.get_memory(&mut store, "memory").unwrap();
        let mut buf = [0u8; 7];
        mem.read(&store, 32, &mut buf).unwrap();
        assert_eq!(&buf, b"radbyte");
    }

    /// Module importing `radbyte.tick() -> ()` and exporting
    /// `run() -> ()` whose body loops forever calling the host `tick`
    /// (a host call is an opaque side-effect Cranelift cannot optimise
    /// away, unlike an empty/invariant loop; fuel consumption per
    /// iteration is negligible against the huge test budget, so only
    /// the epoch deadline can stop it).
    fn infinite_loop_wasm() -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut push_sec = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        push_sec(1, &[1, 0x60, 0, 0]); // type 0: () -> ()
        let mut imp = vec![1, 7];
        imp.extend_from_slice(b"radbyte");
        imp.push(4);
        imp.extend_from_slice(b"tick");
        imp.extend_from_slice(&[0x00, 0x00]);
        push_sec(2, &imp);
        push_sec(3, &[1, 0]); // func 1 -> type 0
        let mut exp = vec![1, 3];
        exp.extend_from_slice(b"run");
        exp.extend_from_slice(&[0x00, 0x01]);
        push_sec(7, &exp);
        // body: locals=0; loop (void): call 0 (tick); br 0 (back to the
        // loop header — falling through a `loop` end would exit it); end; end
        push_sec(
            10,
            &[1, 9, 0, 0x03, 0x40, 0x10, 0x00, 0x0C, 0x00, 0x0B, 0x0B],
        );
        out
    }

    #[test]
    fn epoch_deadline_traps_infinite_loop_with_huge_fuel() {
        // Fuel is effectively unbounded, so the epoch deadline is the only
        // mechanism that can stop this guest: the global ticker thread
        // must advance this engine's epoch past the 50ms deadline.
        let limits = WasmLimits::new(
            u64::MAX / 2,
            WasmLimits::DEFAULT_MAX_MEMORY_BYTES,
            Duration::from_millis(50),
        );
        let engine = limits.engine().unwrap();
        let module = Module::new(&engine, infinite_loop_wasm()).unwrap();
        static TICKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let mut linker = Linker::<WasmResourceLimiter>::new(&engine);
        linker
            .func_wrap(
                "radbyte",
                "tick",
                |_caller: Caller<'_, WasmResourceLimiter>| {
                    TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                },
            )
            .unwrap();
        let mut store = Store::new(&engine, limits.resource_limiter());
        store.limiter(|state| state);
        prepare_hook_store(&mut store, &limits).unwrap();
        let instance = linker.instantiate(&mut store, &module).unwrap();
        let run = instance
            .get_typed_func::<(), ()>(&mut store, "run")
            .unwrap();

        let started = Instant::now();
        let result = run.call(&mut store, ());
        let elapsed = started.elapsed();

        assert!(
            result.is_err(),
            "epoch deadline must trap the infinite loop, got {result:?} after {} ticks in {elapsed:?}",
            TICKS.load(std::sync::atomic::Ordering::Relaxed)
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "loop must be trapped promptly by the epoch deadline, took {elapsed:?}"
        );
        // `Display` only shows the wasm backtrace; the trap reason is in
        // the anyhow cause chain (wasmtime 50 surfaces an expired epoch
        // deadline as "wasm trap: interrupt").
        let err = format!("{:?}", result.unwrap_err());
        assert!(
            err.contains("interrupt"),
            "trap should be the epoch-deadline interrupt, got: {err}"
        );
    }
}
