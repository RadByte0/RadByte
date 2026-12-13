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
//! Hook stores/instances are deliberately **not** pooled. Both hosts cache
//! the compiled `wasmtime::Module`, the `wasmtime::Engine`, and the
//! `wasmtime::Linker` once at load (the expensive compile/link steps), and
//! create a fresh `Store` + `Instance` per hook call. Pooling a store across
//! calls would leak guest globals/memory between hooks — the current
//! fresh-store semantics give every hook a pristine guest, and the guest
//! `start` section runs per hook as guests expect (wasmtime's
//! `Linker::instantiate` executes the start section like wasmi's former
//! `InstancePre::start`). `Store::new` is cheap relative to instantiation;
//! the linker/module caching above is the accepted reuse win.
//!
//! The one exception is **worldgen guests** (Stage 2b-2): filling a chunk
//! touches ~98k blocks per call, so a purpose-built thread-local instance
//! pool ([`call_worldgen_chunk`]) keeps one `Store` + `Instance` (and its
//! cached `TypedFunc`s) per worker thread per worldgen module. Worldgen
//! exports are pure functions of their arguments plus the guest's own
//! buffer, so cross-call state leakage is a documented part of the ABI
//! (guests cache `rad_resolve_block` results in statics); a trap, fuel or
//! epoch failure discards the pooled instance instead of reusing it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use wasmtime::{
    Caller, Config, Engine, EngineWeak, Extern, Instance, Linker, Memory, Module, ResourceLimiter,
    Store, TypedFunc,
};

use crate::registry_provider::RegistryProvider;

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

/// Fuel budget for one worldgen chunk call. Filling the largest chunk
/// (`16 * 384 * 16 = 98,304` blocks) with simple guest loops costs a few
/// million instructions; `200M` leaves generous headroom (roughly
/// 2,000 fuel per block) for noise/density-style guests while staying a
/// finite deterministic bound. The wall-clock epoch deadline
/// ([`WORLDGEN_WALL_CLOCK`]) is the primary bound in practice.
pub const WORLDGEN_FUEL_PER_CHUNK: u64 = 200_000_000;
/// Wall-clock budget for one worldgen chunk call, enforced as an epoch
/// deadline. Chunk generation runs on background rayon workers outside
/// the tick loop, so `2s` per chunk is affordable where the `50ms` hook
/// budget would starve real generators.
pub const WORLDGEN_WALL_CLOCK: Duration = Duration::from_secs(2);

/// Guest export: `radon_worldgen_chunk(cx, cz, seed, dimension, min_y,
/// height) -> i32` (`1` = buffer filled, `0` = decline).
pub const WORLDGEN_CHUNK_EXPORT: &str = "radon_worldgen_chunk";
/// Guest export: `radon_worldgen_blocks() -> i32` (pointer to the guest's
/// flat `u16` buffer, element `((y-min_y) << 8) | ((z&15) << 4) | (x&15)`).
pub const WORLDGEN_BLOCKS_EXPORT: &str = "radon_worldgen_blocks";
/// Guest export: `radon_worldgen_blocks_len() -> i32` (element count; must
/// equal `16 * height * 16`).
pub const WORLDGEN_BLOCKS_LEN_EXPORT: &str = "radon_worldgen_blocks_len";
/// Host import (module `"radbyte"`): `rad_resolve_block(name_ptr, name_len)
/// -> i32` resolving a block name to its default state ID, or `-1`.
pub const WORLDGEN_RESOLVE_BLOCK_IMPORT: &str = "rad_resolve_block";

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

    /// Limits for one worldgen chunk call: [`WORLDGEN_FUEL_PER_CHUNK`]
    /// fuel and a [`WORLDGEN_WALL_CLOCK`] epoch deadline (see the
    /// constants for the budget rationale).
    #[must_use]
    pub const fn worldgen() -> Self {
        Self::new(
            WORLDGEN_FUEL_PER_CHUNK,
            Self::DEFAULT_MAX_MEMORY_BYTES,
            WORLDGEN_WALL_CLOCK,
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
    /// enabled, the Wasm operand stack capped, and extra Wasm proposals
    /// disabled (plan item 3.4).
    ///
    /// Disabled: multi-memory, memory64, tail-call, extended-const, SIMD,
    /// relaxed SIMD and GC. The features modern rustc emits by default for
    /// `wasm32-unknown-unknown` (bulk memory, reference types,
    /// sign-extension, saturating float-to-int, multi-value, mutable
    /// globals) are kept at wasmtime's defaults — disabling them would
    /// reject ordinary compiled guests. `wasm_function_references` and
    /// `wasm_exceptions` are not toggled here: wasmtime 50 only exposes
    /// those `Config` methods with its `gc` crate feature, which this
    /// workspace does not enable (GC is disabled below, so neither proposal
    /// is available). The threads proposal needs no toggle here: the
    /// `threads` wasmtime crate feature is not enabled, so
    /// `Config::wasm_threads` does not exist and shared memories/atomics
    /// are unavailable.
    #[must_use]
    pub fn engine_config(&self) -> Config {
        let mut cfg = Config::default();
        cfg.consume_fuel(true);
        cfg.epoch_interruption(true);
        cfg.wasm_multi_memory(false);
        cfg.wasm_memory64(false);
        cfg.wasm_tail_call(false);
        cfg.wasm_extended_const(false);
        cfg.wasm_simd(false);
        cfg.wasm_relaxed_simd(false);
        cfg.wasm_gc(false);
        // Cap the Wasm operand stack (wasmtime default: 512 KiB) at
        // 256 KiB; fuel/epoch/table caps already bound guest execution.
        cfg.max_wasm_stack(256 * 1024);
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
/// thread on first use. Registering the same engine twice is a no-op
/// (duplicates would advance that engine's epoch multiple times per tick);
/// [`WasmLimits::engine`] does this for you. Dead engines are pruned on each
/// tick via [`EngineWeak`] upgrade failure.
pub fn register_epoch_engine(engine: &Engine) {
    EPOCH_TICKER_STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("radbyte-wasm-epoch".to_owned())
            .spawn(|| {
                loop {
                    std::thread::sleep(EPOCH_TICK);
                    tick_registered_engines();
                }
            })
            .expect("failed to spawn wasm epoch ticker thread");
    });
    let mut engines = epoch_engines_lock();
    let already_registered = engines
        .iter()
        .filter_map(EngineWeak::upgrade)
        .any(|existing| Engine::same(&existing, engine));
    if !already_registered {
        engines.push(engine.weak());
    }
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

/// Per-call host state for a pooled worldgen guest instance.
///
/// `provider` answers the one worldgen host function
/// (`rad_resolve_block`); it is refreshed on every pooled call so a
/// re-registered registry provider takes effect without rebuilding the
/// instance. `None` (the throwaway registration probe) resolves every
/// name to `-1`.
pub struct WorldgenHostState {
    /// Registry provider behind `rad_resolve_block`, when threaded in.
    pub provider: Option<Arc<dyn RegistryProvider>>,
    /// Wasmtime resource limiter for this guest's store.
    pub resource_limiter: WasmResourceLimiter,
}

impl WorldgenHostState {
    /// Builds host state around `provider` with default resource caps.
    #[must_use]
    pub fn new(provider: Option<Arc<dyn RegistryProvider>>, limits: &WasmLimits) -> Self {
        Self {
            provider,
            resource_limiter: limits.resource_limiter(),
        }
    }
}

/// Builds the minimal linker for worldgen guest instances: only
/// `radbyte.rad_resolve_block(name_ptr: i32, name_len: i32) -> i32` is
/// registered (resolving via the host state's registry provider
/// `block_by_name` -> `default_state`, or `-1` when unknown / no provider
/// is threaded in). Worldgen guests importing any other host function
/// fail instantiation against this linker, which the registration probe
/// treats as "not a worldgen guest" (their hook exports, if any, still
/// load through the version host's full hook linker).
#[must_use]
pub fn build_worldgen_linker(engine: &Engine) -> Linker<WorldgenHostState> {
    let mut linker = Linker::<WorldgenHostState>::new(engine);
    let _ = linker.func_wrap(
        "radbyte",
        WORLDGEN_RESOLVE_BLOCK_IMPORT,
        |mut caller: Caller<'_, WorldgenHostState>, ptr: i32, len: i32| -> i32 {
            let Some(name) = read_guest_str(&mut caller, ptr, len) else {
                return -1;
            };
            let Some(provider) = caller.data().provider.clone() else {
                return -1;
            };
            provider
                .block_by_name(&name)
                .map_or(-1, |entry| i32::from(entry.default_state))
        },
    );
    linker
}

/// A pooled worldgen instance: one guest `Store`/`Instance` per worker
/// thread, with its typed exports cached. The `Arc<Module>` is kept
/// alive for as long as the entry sits in the pool, which pins the pool
/// key (`Arc::as_ptr`) against reuse-by-a-different-module.
struct PooledWorldgenInstance {
    _module: Arc<Module>,
    store: Store<WorldgenHostState>,
    _instance: Instance,
    chunk: TypedFunc<(i32, i32, i64, i32, i32, i32), i32>,
    blocks: TypedFunc<(), i32>,
    blocks_len: TypedFunc<(), i32>,
    memory: Memory,
    /// Pool epoch this entry was created under (see
    /// [`bump_worldgen_pool_epoch`]).
    epoch: u64,
}

/// Epoch of the thread-local worldgen instance pool.
///
/// Pooled entries pin their `Arc<Module>` in TLS for the lifetime of the
/// worker thread, so a reloaded worldgen module would otherwise leak its old
/// compiled module (several MiB) forever. Bumping the epoch makes every
/// thread drop its whole pool on the next checkout.
static WORLDGEN_POOL_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Bumps the worldgen instance pool epoch.
///
/// Call this whenever worldgen modules are reloaded or a
/// `WorldgenGuestRegistry` is rebuilt (for example on `/reload`): each
/// worker thread then discards its pooled instances on the next checkout,
/// releasing the pinned `Arc<Module>`s instead of keeping them alive until
/// the thread exits. The registry lives outside this crate
/// (`RadVersions`), so its construction/reload path is responsible for
/// calling this function.
pub fn bump_worldgen_pool_epoch() {
    WORLDGEN_POOL_EPOCH.fetch_add(1, Ordering::SeqCst);
}

fn current_worldgen_pool_epoch() -> u64 {
    WORLDGEN_POOL_EPOCH.load(Ordering::SeqCst)
}

/// Takes the pooled instance for `key`, first clearing the whole
/// thread-local pool when it holds any entry from an older epoch (see
/// [`bump_worldgen_pool_epoch`]).
fn take_pooled_worldgen_instance(key: usize, epoch: u64) -> Option<PooledWorldgenInstance> {
    WORLDGEN_INSTANCE_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.values().any(|entry| entry.epoch != epoch) {
            pool.clear();
        }
        pool.remove(&key)
    })
}

thread_local! {
    /// One pooled instance per (worker thread, worldgen module). Entries
    /// are checked out for the duration of a call (take-out / put-back),
    /// so a `Store` is never borrowed across the guest call boundary and
    /// re-entrant calls for the same module simply build a second
    /// instance for their duration.
    static WORLDGEN_INSTANCE_POOL: RefCell<HashMap<usize, PooledWorldgenInstance>> =
        RefCell::new(HashMap::new());
}

/// Number of pooled worldgen instances on the current thread (tests).
#[cfg(test)]
fn pooled_worldgen_instance_count() -> usize {
    WORLDGEN_INSTANCE_POOL.with(|pool| pool.borrow().len())
}

/// Whether the pool on the current thread holds an instance for `module`
/// (tests).
#[cfg(test)]
fn pool_contains(module: &Arc<Module>) -> bool {
    let key = Arc::as_ptr(module) as usize;
    WORLDGEN_INSTANCE_POOL.with(|pool| pool.borrow().contains_key(&key))
}

/// Arms a worldgen store for one chunk call: fresh fuel plus an epoch
/// deadline from `limits`, both set *before* the guest runs.
fn arm_worldgen_store(
    store: &mut Store<WorldgenHostState>,
    limits: &WasmLimits,
) -> Result<(), wasmtime::Error> {
    store.set_fuel(limits.fuel_per_hook)?;
    store.epoch_deadline_trap();
    store.set_epoch_deadline(epoch_ticks_for(limits.wall_clock));
    Ok(())
}

/// Instantiates a fresh worldgen guest (pool miss path), returning the
/// pooled entry. Fails when the guest imports anything beyond
/// `rad_resolve_block`, lacks the worldgen exports/memory, or exports
/// them with the wrong signatures.
fn instantiate_worldgen_instance(
    module: &Arc<Module>,
    engine: &Engine,
    linker: &Linker<WorldgenHostState>,
    provider: &Arc<dyn RegistryProvider>,
    limits: &WasmLimits,
    epoch: u64,
) -> Result<PooledWorldgenInstance, String> {
    let mut store = Store::new(
        engine,
        WorldgenHostState::new(Some(provider.clone()), limits),
    );
    store.limiter(|state| &mut state.resource_limiter);
    arm_worldgen_store(&mut store, limits).map_err(|e| e.to_string())?;
    let instance = linker
        .instantiate(&mut store, module)
        .map_err(|e| format!("worldgen instantiate failed: {e:?}"))?;
    let chunk = instance
        .get_typed_func(&mut store, WORLDGEN_CHUNK_EXPORT)
        .map_err(|e| format!("worldgen chunk export: {e:?}"))?;
    let blocks = instance
        .get_typed_func(&mut store, WORLDGEN_BLOCKS_EXPORT)
        .map_err(|e| format!("worldgen blocks export: {e:?}"))?;
    let blocks_len = instance
        .get_typed_func(&mut store, WORLDGEN_BLOCKS_LEN_EXPORT)
        .map_err(|e| format!("worldgen blocks-len export: {e:?}"))?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or_else(|| "worldgen guest exports no \"memory\"".to_owned())?;
    Ok(PooledWorldgenInstance {
        _module: Arc::clone(module),
        store,
        _instance: instance,
        chunk,
        blocks,
        blocks_len,
        memory,
        epoch,
    })
}

/// Probes whether `module` is a usable worldgen guest by instantiating
/// it once on a throwaway store with the minimal worldgen linker.
///
/// Returns `Ok(true)` when instantiation succeeds and all three
/// worldgen exports + `"memory"` are present with the expected
/// signatures; `Ok(false)` when the module simply does not export
/// [`WORLDGEN_CHUNK_EXPORT`] (an ordinary hook radon); and `Err(reason)`
/// when the guest claims the export but cannot run as a worldgen guest
/// (unsatisfiable imports, missing companion exports, wrong
/// signatures). The probe instance is discarded — the start section
/// runs (bounded by `limits`) but guest state never reaches the pool.
pub fn probe_worldgen_module(
    module: &Module,
    engine: &Engine,
    linker: &Linker<WorldgenHostState>,
    limits: &WasmLimits,
) -> Result<bool, String> {
    if !module
        .exports()
        .any(|export| export.name() == WORLDGEN_CHUNK_EXPORT)
    {
        return Ok(false);
    }
    let mut store = Store::new(engine, WorldgenHostState::new(None, limits));
    store.limiter(|state| &mut state.resource_limiter);
    arm_worldgen_store(&mut store, limits).map_err(|e| e.to_string())?;
    let instance = linker
        .instantiate(&mut store, module)
        .map_err(|e| format!("worldgen instantiate failed: {e:?}"))?;
    for name in [WORLDGEN_BLOCKS_EXPORT, WORLDGEN_BLOCKS_LEN_EXPORT] {
        if instance.get_func(&mut store, name).is_none() {
            return Err(format!("worldgen guest is missing export {name}"));
        }
    }
    instance
        .get_typed_func::<(i32, i32, i64, i32, i32, i32), i32>(&mut store, WORLDGEN_CHUNK_EXPORT)
        .map_err(|e| format!("worldgen chunk export signature: {e:?}"))?;
    instance
        .get_typed_func::<(), i32>(&mut store, WORLDGEN_BLOCKS_EXPORT)
        .map_err(|e| format!("worldgen blocks export signature: {e:?}"))?;
    instance
        .get_typed_func::<(), i32>(&mut store, WORLDGEN_BLOCKS_LEN_EXPORT)
        .map_err(|e| format!("worldgen blocks-len export signature: {e:?}"))?;
    if instance.get_memory(&mut store, "memory").is_none() {
        return Err("worldgen guest exports no \"memory\"".to_owned());
    }
    Ok(true)
}

/// Runs one worldgen chunk call against the thread-local instance pool.
///
/// Takes the pooled instance for `module` out of the pool (building and
/// instantiating one on a miss), refreshes the host-state provider,
/// arms fuel + epoch deadline from `limits`, and calls
/// `radon_worldgen_chunk(cx, cz, seed, dimension, min_y, height)`:
///
/// - returns `1`: reads `radon_worldgen_blocks()` /
///   `radon_worldgen_blocks_len()` (which must equal
///   `16 * height * 16`), decodes the flat `u16` buffer (little-endian,
///   index `((y-min_y) << 8) | ((z&15) << 4) | (x&15)`) and yields
///   `Ok(Some(blocks))`, returning the instance to the pool;
/// - returns `0`: the guest declines this chunk — `Ok(None)`, instance
///   kept in the pool;
/// - any other return, a trap (guest `unreachable`, fuel exhaustion,
///   epoch expiry, host error), or a malformed buffer pointer/length:
///   the pooled instance is **discarded** (dropped, never returned) and
///   `Err(reason)` is yielded so the caller falls back to vanilla
///   generation; the next call rebuilds a fresh instance.
#[allow(clippy::too_many_arguments)]
pub fn call_worldgen_chunk(
    module: &Arc<Module>,
    engine: &Engine,
    linker: &Linker<WorldgenHostState>,
    provider: Arc<dyn RegistryProvider>,
    limits: &WasmLimits,
    cx: i32,
    cz: i32,
    seed: i64,
    dimension: i32,
    min_y: i32,
    height: i32,
) -> Result<Option<Vec<u16>>, String> {
    let key = Arc::as_ptr(module) as usize;
    let epoch = current_worldgen_pool_epoch();
    let mut pooled = match take_pooled_worldgen_instance(key, epoch) {
        Some(pooled) => pooled,
        None => instantiate_worldgen_instance(module, engine, linker, &provider, limits, epoch)?,
    };
    pooled.store.data_mut().provider = Some(provider);
    if let Err(e) = arm_worldgen_store(&mut pooled.store, limits) {
        return Err(format!("worldgen store arm failed: {e:?}"));
    }
    let outcome = pooled
        .chunk
        .call(&mut pooled.store, (cx, cz, seed, dimension, min_y, height));
    let outcome = match outcome {
        Ok(0) => {
            WORLDGEN_INSTANCE_POOL.with(|pool| {
                pool.borrow_mut().insert(key, pooled);
            });
            return Ok(None);
        }
        Ok(1) => Ok(()),
        Ok(other) => Err(format!(
            "radon_worldgen_chunk returned {other}, expected 0 (decline) or 1 (filled)"
        )),
        Err(e) => Err(format!("radon_worldgen_chunk trapped: {e:?}")),
    };
    // On error the pooled instance is discarded: `pooled` (and its
    // trapped store) drops here instead of returning to the pool.
    outcome?;
    let read_back = (|| -> Result<Vec<u16>, String> {
        let ptr = pooled
            .blocks
            .call(&mut pooled.store, ())
            .map_err(|e| format!("radon_worldgen_blocks trapped: {e:?}"))?;
        let len = pooled
            .blocks_len
            .call(&mut pooled.store, ())
            .map_err(|e| format!("radon_worldgen_blocks_len trapped: {e:?}"))?;
        let expected = i64::from(height)
            .checked_mul(16 * 16)
            .ok_or_else(|| "worldgen height overflow".to_owned())?;
        if i64::from(len) != expected {
            return Err(format!(
                "radon_worldgen_blocks_len returned {len}, expected {expected} (16*height*16)"
            ));
        }
        let offset = usize::try_from(ptr)
            .map_err(|_| format!("radon_worldgen_blocks returned negative pointer {ptr}"))?;
        let byte_len = usize::try_from(len)
            .ok()
            .and_then(|count| count.checked_mul(2))
            .ok_or_else(|| "worldgen buffer length overflow".to_owned())?;
        let data = pooled.memory.data(&pooled.store);
        let end = offset
            .checked_add(byte_len)
            .ok_or_else(|| "worldgen buffer length overflow".to_owned())?;
        let raw = data
            .get(offset..end)
            .ok_or_else(|| "worldgen buffer read failed: out of bounds memory access".to_owned())?;
        #[allow(clippy::chunks_exact_to_as_chunks)]
        let blocks = raw
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        Ok(blocks)
    })();
    match read_back {
        Ok(blocks) => {
            WORLDGEN_INSTANCE_POOL.with(|pool| {
                pool.borrow_mut().insert(key, pooled);
            });
            Ok(Some(blocks))
        }
        // Malformed buffer: discard the instance like a trap.
        Err(reason) => Err(reason),
    }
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

/// Verifies a signed `.radon` v2 package: SHA-256 content digest first, then
/// the Ed25519 signature over [`RadonPackage::signing_payload`] against the
/// trusted key whose id exactly matches `pkg.signer_key_id`.
///
/// Returns the signer key id on success. Fail-closed: every failure mode
/// (missing digest/signature/signer id, unknown signer, malformed trusted
/// key, bad signature) is an `Err` with a human-readable reason.
pub fn verify_radon_signature(
    pkg: &radon_abi::package::RadonPackage,
    trusted: &[(String, [u8; 32])],
) -> Result<String, String> {
    pkg.verify_content_sha256()
        .map_err(|e| format!("radon package integrity check failed: {e}"))?;
    let signature = pkg
        .signature
        .ok_or_else(|| "unsigned radon package: missing signature".to_owned())?;
    let signer_key_id = pkg
        .signer_key_id
        .clone()
        .ok_or_else(|| "signed radon package without signer_key_id".to_owned())?;
    let (_, public_key) = trusted
        .iter()
        .find(|(id, _)| *id == signer_key_id)
        .ok_or_else(|| format!("unknown radon signer '{signer_key_id}'"))?;
    let verifying_key = ed25519_dalek::VerifyingKey::from_bytes(public_key)
        .map_err(|e| format!("invalid trusted radon public key for '{signer_key_id}': {e}"))?;
    let signature = ed25519_dalek::Signature::from_bytes(&signature);
    use ed25519_dalek::Verifier as _;
    verifying_key
        .verify(&pkg.signing_payload(), &signature)
        .map_err(|_| format!("radon signature verification failed for '{signer_key_id}'"))?;
    Ok(signer_key_id)
}

/// Combined SHA-256 + Ed25519 verification for `.radon` package loaders.
/// Currently identical to [`verify_radon_signature`] (which already checks
/// the content digest before the signature); loaders hostile to surprises
/// should call this name so the intent ("fully verified package") is clear.
pub fn verify_radon_package(
    pkg: &radon_abi::package::RadonPackage,
    trusted: &[(String, [u8; 32])],
) -> Result<String, String> {
    verify_radon_signature(pkg, trusted)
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
        // SIMD (v128 parameter type, disabled in engine_config).
        let mut simd = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        simd.extend_from_slice(&[1, 5, 1, 0x60, 1, 0x7B, 0]);
        assert!(
            Module::new(&engine, &simd).is_err(),
            "SIMD module must be rejected"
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

    /// Unsigned LEB128 encoding for section/body lengths in hand-built
    /// test modules.
    fn leb128(mut value: u32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = (value & 0x7F) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return out;
            }
        }
    }

    /// Signed LEB128 encoding for `i32.const` operands (values like 256
    /// and 1024 need two bytes).
    fn sleb128(mut value: i32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = (value & 0x7F) as u8;
            value >>= 7;
            let sign_bit_set = byte & 0x40 != 0;
            if (value == 0 && !sign_bit_set) || (value == -1 && sign_bit_set) {
                out.push(byte);
                return out;
            }
            byte |= 0x80;
            out.push(byte);
        }
    }

    fn push_section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
        out.push(id);
        out.extend_from_slice(&leb128(body.len() as u32));
        out.extend_from_slice(body);
    }

    /// Hand-built worldgen guest (`rad_resolve_block` import, mutable
    /// height global, 4 memory pages):
    ///
    /// - `radon_worldgen_chunk`: declines (0) unless `dimension == 0`;
    ///   resolves `"minecraft:bedrock"` (declines on `-1`), then fills
    ///   the whole `16*height*16` buffer at offset 1024 with the bedrock
    ///   state for the first section (256 entries) and air above;
    /// - `radon_worldgen_blocks()` -> 1024, `..._len()` -> `height << 8`.
    ///
    /// With `trap = true` the chunk export instead loops forever
    /// calling `rad_resolve_block` (a host call Cranelift cannot
    /// optimise away), so only the epoch deadline/fuel can stop it.
    fn worldgen_guest_wasm(trap: bool) -> Vec<u8> {
        fn chunk_body(trap: bool) -> Vec<u8> {
            let mut body = Vec::new();
            if trap {
                body.push(0x00); // locals: none
                body.extend_from_slice(&[
                    0x03, 0x40, // loop
                    0x41, 0x00, 0x41, 17, 0x10, 0x00, // resolve(0, 17)
                    0x1A, // drop
                    0x0C, 0x00, // br loop
                    0x0B, // end loop
                    0x41, 1, 0x0B,
                ]);
                return body;
            }
            body.extend_from_slice(&[0x01, 0x03, 0x7F]); // 3 i32 locals (idx 6,7,8)
            // if dimension(3) != 0 { return 0 }
            body.extend_from_slice(&[
                0x20, 3, 0x41, 0x00, 0x47, 0x04, 0x40, 0x41, 0x00, 0x0F, 0x0B,
            ]);
            // bedrock(8) = rad_resolve_block(0, 17)
            body.extend_from_slice(&[0x41, 0x00, 0x41, 17, 0x10, 0x00, 0x21, 8]);
            // if bedrock < 0 { return 0 }
            body.extend_from_slice(&[
                0x20, 8, 0x41, 0x00, 0x48, 0x04, 0x40, 0x41, 0x00, 0x0F, 0x0B,
            ]);
            // global height = param 5; total(6) = height << 8; i(7) = 0
            body.extend_from_slice(&[0x20, 5, 0x24, 0x00]);
            body.extend_from_slice(&[0x20, 5, 0x41, 8, 0x74, 0x21, 6]);
            body.extend_from_slice(&[0x41, 0x00, 0x21, 7]);
            // block { loop { if i >=u total break; ...; i++; br loop } }
            body.extend_from_slice(&[0x02, 0x40, 0x03, 0x40]);
            body.extend_from_slice(&[0x20, 7, 0x20, 6, 0x4F, 0x0D, 0x01]);
            // addr = 1024 + i*2
            body.push(0x41);
            body.extend_from_slice(&sleb128(1024));
            body.extend_from_slice(&[0x20, 7, 0x41, 2, 0x6C, 0x6A]);
            // value = i <u 256 ? bedrock : 0
            body.extend_from_slice(&[0x20, 7]);
            body.push(0x41);
            body.extend_from_slice(&sleb128(256));
            body.extend_from_slice(&[0x49, 0x04, 0x7F, 0x20, 8, 0x05, 0x41, 0x00, 0x0B]);
            // i32.store16(align=1, offset=0); i++; br loop
            body.extend_from_slice(&[0x3B, 0x01, 0x00]);
            body.extend_from_slice(&[0x20, 7, 0x41, 1, 0x6A, 0x21, 7, 0x0C, 0x00]);
            body.extend_from_slice(&[0x0B, 0x0B]); // end loop, end block
            body.extend_from_slice(&[0x41, 1, 0x0B]);
            body
        }

        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        // Types: 0: (i32,i32)->i32, 1: (i32,i32,i64,i32,i32,i32)->i32, 2: ()->i32
        push_section(
            &mut out,
            1,
            &[
                3, 0x60, 2, 0x7F, 0x7F, 1, 0x7F, 0x60, 6, 0x7F, 0x7F, 0x7E, 0x7F, 0x7F, 0x7F, 1,
                0x7F, 0x60, 0, 1, 0x7F,
            ],
        );
        // Import radbyte.rad_resolve_block : type 0
        let mut imp = vec![1, 7];
        imp.extend_from_slice(b"radbyte");
        imp.push(17);
        imp.extend_from_slice(b"rad_resolve_block");
        imp.extend_from_slice(&[0x00, 0x00]);
        push_section(&mut out, 2, &imp);
        // Functions: chunk->1, blocks->2, len->2
        push_section(&mut out, 3, &[3, 1, 2, 2]);
        // Memory: min 4 pages (buffer at 1024 needs 1024 + 196608 bytes)
        push_section(&mut out, 5, &[1, 0, 4]);
        // Global: mutable i32 height, init 0
        push_section(&mut out, 6, &[1, 0x7F, 0x01, 0x41, 0x00, 0x0B]);
        // Exports
        let mut exp = vec![4];
        exp.push(6);
        exp.extend_from_slice(b"memory");
        exp.extend_from_slice(&[0x02, 0x00]);
        exp.push(20);
        exp.extend_from_slice(b"radon_worldgen_chunk");
        exp.extend_from_slice(&[0x00, 0x01]);
        exp.push(21);
        exp.extend_from_slice(b"radon_worldgen_blocks");
        exp.extend_from_slice(&[0x00, 0x02]);
        exp.push(25);
        exp.extend_from_slice(b"radon_worldgen_blocks_len");
        exp.extend_from_slice(&[0x00, 0x03]);
        push_section(&mut out, 7, &exp);
        // Code
        let blocks_body = [0x00, 0x41, 0x80, 0x08, 0x0B]; // i32.const 1024 (sleb)
        let len_body = [0x00, 0x23, 0x00, 0x41, 8, 0x74, 0x0B]; // global.get 0 << 8
        let chunk = chunk_body(trap);
        let mut code = vec![3];
        code.extend_from_slice(&leb128(chunk.len() as u32));
        code.extend_from_slice(&chunk);
        code.extend_from_slice(&leb128(blocks_body.len() as u32));
        code.extend_from_slice(&blocks_body);
        code.extend_from_slice(&leb128(len_body.len() as u32));
        code.extend_from_slice(&len_body);
        push_section(&mut out, 10, &code);
        // Data: "minecraft:bedrock" at offset 0
        let mut data = vec![1, 0x00, 0x41, 0x00, 0x0B, 17];
        data.extend_from_slice(b"minecraft:bedrock");
        push_section(&mut out, 11, &data);
        out
    }

    /// Registry provider knowing only `"minecraft:bedrock"` (state 42).
    struct BedrockOnlyProvider;

    impl RegistryProvider for BedrockOnlyProvider {
        fn metadata(&self) -> crate::registry_provider::VersionMetadata {
            crate::registry_provider::VersionMetadata {
                game_version: "test".into(),
                protocol_version: 777,
                world_data_version: 0,
                source: "wasm-host-test".into(),
                is_synthetic_fixture: true,
            }
        }

        fn block_by_name(
            &self,
            name: &str,
        ) -> Option<crate::registry_provider::BlockRegistryEntry> {
            (name == "minecraft:bedrock").then(|| crate::registry_provider::BlockRegistryEntry {
                block_id: 1,
                name: name.to_owned(),
                default_state: 42,
                min_state: 42,
                max_state: 42,
            })
        }

        fn block_by_state(
            &self,
            state: u16,
        ) -> Option<crate::registry_provider::BlockRegistryEntry> {
            (state == 42).then(|| crate::registry_provider::BlockRegistryEntry {
                block_id: 1,
                name: "minecraft:bedrock".into(),
                default_state: 42,
                min_state: 42,
                max_state: 42,
            })
        }

        fn item_by_name(&self, _name: &str) -> Option<i32> {
            None
        }

        fn item_name_by_id(&self, _id: i32) -> Option<&str> {
            None
        }

        fn entity_by_name(&self, _name: &str) -> Option<i32> {
            None
        }

        fn menu_by_name(&self, _name: &str) -> Option<i32> {
            None
        }

        fn block_tags(
            &self,
        ) -> Result<
            Vec<crate::registry_provider::TagDefinition>,
            crate::registry_provider::RegistryProviderError,
        > {
            Ok(Vec::new())
        }

        fn item_tags(
            &self,
        ) -> Result<
            Vec<crate::registry_provider::TagDefinition>,
            crate::registry_provider::RegistryProviderError,
        > {
            Ok(Vec::new())
        }

        fn core_registry_tags(
            &self,
        ) -> Result<
            Vec<crate::registry_provider::RegistryTagSet>,
            crate::registry_provider::RegistryProviderError,
        > {
            Ok(Vec::new())
        }
    }

    #[test]
    fn worldgen_limits_preset_and_probe() {
        let limits = WasmLimits::worldgen();
        assert_eq!(limits.fuel_per_hook, 200_000_000);
        assert_eq!(limits.wall_clock, Duration::from_secs(2));
        assert_eq!(epoch_ticks_for(limits.wall_clock), 200);

        let engine = limits.engine().unwrap();
        let linker = build_worldgen_linker(&engine);
        let fill = Arc::new(Module::new(&engine, worldgen_guest_wasm(false)).unwrap());
        assert!(
            probe_worldgen_module(&fill, &engine, &linker, &limits).unwrap(),
            "hand-built worldgen guest must probe as worldgen"
        );
        // The echo module has no radon_worldgen_chunk export: not worldgen.
        let echo = Module::new(&engine, echo_test_wasm()).unwrap();
        assert!(!probe_worldgen_module(&echo, &engine, &linker, &limits).unwrap());
    }

    #[test]
    fn worldgen_pool_fills_declines_and_reuses() {
        let limits = WasmLimits::worldgen();
        let engine = limits.engine().unwrap();
        let linker = build_worldgen_linker(&engine);
        let module = Arc::new(Module::new(&engine, worldgen_guest_wasm(false)).unwrap());
        let provider: Arc<dyn RegistryProvider> = Arc::new(BedrockOnlyProvider);

        // Dimension 0: filled buffer, bedrock floor section + air above.
        let blocks = call_worldgen_chunk(
            &module,
            &engine,
            &linker,
            provider.clone(),
            &limits,
            0,
            0,
            123,
            0,
            -64,
            384,
        )
        .unwrap()
        .expect("dimension 0 fills");
        assert_eq!(blocks.len(), 16 * 384 * 16);
        assert!(
            blocks[..256].iter().all(|&state| state == 42),
            "floor section"
        );
        assert!(
            blocks[256..].iter().all(|&state| state == 0),
            "air above floor"
        );
        assert!(
            pool_contains(&module),
            "filled call returns instance to pool"
        );

        // Dimension 1: guest declines; the pooled instance is kept.
        let declined = call_worldgen_chunk(
            &module,
            &engine,
            &linker,
            provider.clone(),
            &limits,
            0,
            0,
            123,
            1,
            0,
            256,
        )
        .unwrap();
        assert_eq!(declined, None);
        assert!(pool_contains(&module), "decline keeps the pooled instance");

        // A second fill at a different height reuses the pooled instance
        // and fully rewrites the (shorter) buffer.
        let shorter = call_worldgen_chunk(
            &module, &engine, &linker, provider, &limits, 3, -2, 999, 0, 0, 256,
        )
        .unwrap()
        .expect("second fill");
        assert_eq!(shorter.len(), 16 * 256 * 16);
        assert!(shorter[..256].iter().all(|&state| state == 42));
        assert!(shorter[256..].iter().all(|&state| state == 0));
        assert_eq!(pooled_worldgen_instance_count(), 1);
    }

    #[test]
    fn worldgen_pool_epoch_bump_discards_stale_instances() {
        let limits = WasmLimits::worldgen();
        let engine = limits.engine().unwrap();
        let linker = build_worldgen_linker(&engine);
        // Two distinct modules: distinct `Arc` keys in the pool.
        let old = Arc::new(Module::new(&engine, worldgen_guest_wasm(false)).unwrap());
        let new = Arc::new(Module::new(&engine, worldgen_guest_wasm(false)).unwrap());
        let provider: Arc<dyn RegistryProvider> = Arc::new(BedrockOnlyProvider);
        let decline = |module: &Arc<Module>| {
            call_worldgen_chunk(
                module,
                &engine,
                &linker,
                provider.clone(),
                &limits,
                0,
                0,
                1,
                1,
                0,
                16,
            )
            .unwrap()
        };
        // A declined call still pools the instance under the current epoch.
        assert_eq!(decline(&old), None);
        assert!(pool_contains(&old));
        bump_worldgen_pool_epoch();
        // The next checkout drops the whole stale pool, releasing the old
        // module's `Arc` instead of pinning it in TLS forever.
        assert_eq!(decline(&new), None);
        assert!(
            !pool_contains(&old),
            "epoch bump must drop the old pooled module"
        );
        assert!(pool_contains(&new));
    }

    #[test]
    fn worldgen_pool_discards_trapping_instance() {
        // Short budget so the infinite-loop guest traps quickly.
        let limits = WasmLimits::new(
            WORLDGEN_FUEL_PER_CHUNK,
            WasmLimits::DEFAULT_MAX_MEMORY_BYTES,
            Duration::from_millis(150),
        );
        let engine = limits.engine().unwrap();
        let linker = build_worldgen_linker(&engine);
        let module = Arc::new(Module::new(&engine, worldgen_guest_wasm(true)).unwrap());
        let provider: Arc<dyn RegistryProvider> = Arc::new(BedrockOnlyProvider);

        for attempt in 1..=2 {
            let started = Instant::now();
            let result = call_worldgen_chunk(
                &module,
                &engine,
                &linker,
                provider.clone(),
                &limits,
                0,
                0,
                1,
                0,
                -64,
                384,
            );
            assert!(
                result.is_err(),
                "attempt {attempt}: infinite loop must trap, got {result:?}"
            );
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "attempt {attempt}: trap must be prompt, took {:?}",
                started.elapsed()
            );
            assert!(
                !pool_contains(&module),
                "attempt {attempt}: trapped instance must be discarded from the pool"
            );
        }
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

    /// Builds a properly signed v2 package with a deterministic test key
    /// (fixed seed bytes; never a real credential).
    fn signed_test_package() -> (radon_abi::package::RadonPackage, [u8; 32]) {
        use ed25519_dalek::Signer;
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let mut pkg = radon_abi::package::RadonPackage::builder("verify-test", "1.0.0")
            .target_nodes(radon_abi::targets::SERVER)
            .signer_key_id("test-signer")
            .payload(b"payload-bytes".to_vec())
            .build()
            .expect("valid v2 package");
        let sig = signing_key.sign(&pkg.signing_payload());
        pkg.signature = Some(sig.to_bytes());
        (pkg, signing_key.verifying_key().to_bytes())
    }

    #[test]
    fn verify_radon_signature_accepts_valid_and_rejects_tampering() {
        let (pkg, public_key) = signed_test_package();
        let trusted = vec![("test-signer".to_owned(), public_key)];

        // Happy path (both helpers).
        assert_eq!(
            verify_radon_signature(&pkg, &trusted).as_deref(),
            Ok("test-signer")
        );
        assert_eq!(
            verify_radon_package(&pkg, &trusted).as_deref(),
            Ok("test-signer")
        );

        // Wrong key under the same signer id.
        let other = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let wrong_trusted = vec![("test-signer".to_owned(), other.verifying_key().to_bytes())];
        assert!(verify_radon_signature(&pkg, &wrong_trusted).is_err());

        // Tampered payload after signing: stored SHA no longer matches.
        let mut tampered = pkg.clone();
        tampered.payload[0] ^= 0xFF;
        assert!(verify_radon_signature(&tampered, &trusted).is_err());

        // Tampered signer id: trusted under the new id with the original
        // key, but the signature covered the original id.
        let mut wrong_signer = pkg.clone();
        wrong_signer.signer_key_id = Some("attacker".into());
        let attacker_trusted = vec![("attacker".to_owned(), public_key)];
        assert!(verify_radon_signature(&wrong_signer, &attacker_trusted).is_err());

        // Tampered signature bytes.
        let mut bad_sig = pkg.clone();
        bad_sig.signature = Some([0xA5; 64]);
        assert!(verify_radon_signature(&bad_sig, &trusted).is_err());

        // Unsigned package.
        let mut unsigned = pkg.clone();
        unsigned.signature = None;
        let err = verify_radon_signature(&unsigned, &trusted).unwrap_err();
        assert!(err.contains("unsigned"), "{err}");

        // Unknown signer id.
        let empty: Vec<(String, [u8; 32])> = Vec::new();
        assert!(verify_radon_signature(&pkg, &empty).is_err());
    }
}
