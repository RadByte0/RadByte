//! Shared `wasmi` host scaffolding for WASM radons (proxy + server).
//!
//! This module is the single source of truth for the sandbox limits and the
//! guest-memory helpers that both hosts (`RadProxy`, `RadVersions/v26_3`)
//! previously duplicated. Each crate still registers its own host functions
//! on top of the shared limits/helpers, because the two host surfaces differ
//! (proxy: host/username/ip/config/deny; server: username/config/chat/
//! broadcast/teleport/set_block).
//!
//! ## Wall-clock deadlines (plan item 3.2)
//! `wasmi` 0.40 (the vendored version in `~/.cargo/registry/src/.../wasmi-0.40.0`)
//! has **no epoch-interruption API**: there is no `Config::epoch_interruption`,
//! no `Store::set_epoch_deadline`, and no engine epoch counter anywhere in the
//! vendored `wasmi`/`wasmi_core` sources (verified by grep; the only
//! interruption mechanism is fuel via `Config::consume_fuel` /
//! `Store::set_fuel`). Epoch interruption exists in Wasmtime, not wasmi.
//! Therefore the wall-clock budget is enforced *cooperatively*: every host
//! function checks [`wall_clock_deadline_exceeded`] against a per-invocation
//! deadline taken from [`WasmLimits::deadline`] and drops/returns early once
//! it passes, while fuel remains the hard bound for guests that never call
//! host functions. Deadline values: proxy `100ms`, server tick hooks `50ms`.
//! Server *action* host functions (`RadVersions/v26_3` radon) go one step
//! further: on deadline expiry they return `Err(wasmi::Error)` from the host
//! closure, trapping the guest immediately so the existing fail-closed hook
//! handling applies; read-only getters keep the cheap `-1` drop.
//!
//! ## Instance pooling decision (plan item 8.18)
//! Stores/instances are deliberately **not** pooled. Both hosts cache the
//! compiled [`wasmi::Module`], the [`wasmi::Engine`], and the
//! [`wasmi::Linker`] once at load (the expensive compile/link steps), and
//! create a fresh `Store` + `Instance` per hook call. Pooling a store across
//! calls would leak guest globals/memory between hooks — the current
//! fresh-store semantics give every hook a pristine guest, and `start`
//! (guest `_start`) runs per hook as guests expect. `Store::new` is cheap
//! relative to instantiation; the linker/module caching above is the
//! accepted reuse win. `TypedFunc` values cannot be cached across calls
//! because they borrow the per-call `Store`.

use std::time::{Duration, Instant};

use wasmi::{Caller, Config, Extern, StoreLimits, StoreLimitsBuilder};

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

/// Sandbox limits for WASM radon guests: fuel per hook, memory cap, and the
/// cooperative wall-clock deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WasmLimits {
    /// Maximum fuel units a single hook invocation may consume.
    pub fuel_per_hook: u64,
    /// Maximum linear memory a single guest instance may allocate.
    pub max_memory_bytes: usize,
    /// Wall-clock budget for a single hook invocation (cooperative; see the
    /// module docs for why this is not a hard interrupt in `wasmi` 0.40).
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

    /// [`StoreLimits`] for a guest store (memory/tables/instances caps shared
    /// by both hosts).
    #[must_use]
    pub fn store_limits(&self) -> StoreLimits {
        StoreLimitsBuilder::new()
            .memory_size(self.max_memory_bytes)
            .table_elements(10_000)
            .instances(4)
            .memories(2)
            .tables(4)
            .build()
    }

    /// Engine [`Config`] with fuel consumption enabled and extra Wasm
    /// proposals disabled (plan item 3.4).
    ///
    /// Vendored wasmi 0.40 (`engine/config.rs`) exposes toggles only for
    /// mutable-global, sign-extension, saturating-float-to-int, multi-value,
    /// multi-memory, bulk-memory, reference-types, tail-call and
    /// extended-const (plus floats/fuel). There are **no** toggles for
    /// memory64, threads or SIMD/relaxed-SIMD in 0.40 (no such features
    /// exist in `wasmi_core` 0.40), so modules using those proposals already
    /// fail validation/translation — nothing to switch off there.
    /// `wasm_multi_memory`, `wasm_tail_call` and `wasm_extended_const` are
    /// disabled: plain wasm32 radon guests need none of them. The features
    /// modern rustc emits by default for `wasm32-unknown-unknown` (bulk
    /// memory, reference types, sign-extension, saturating float-to-int,
    /// multi-value, mutable globals) are explicitly kept enabled —
    /// disabling them would reject ordinary compiled guests.
    #[must_use]
    pub fn engine_config(&self) -> Config {
        let mut cfg = Config::default();
        cfg.consume_fuel(true);
        cfg.wasm_multi_memory(false);
        cfg.wasm_tail_call(false);
        cfg.wasm_extended_const(false);
        cfg.wasm_mutable_global(true);
        cfg.wasm_multi_value(true);
        cfg.wasm_bulk_memory(true);
        cfg.wasm_reference_types(true);
        cfg.wasm_sign_extension(true);
        cfg.wasm_saturating_float_to_int(true);
        cfg
    }

    /// Wall-clock deadline for a hook starting now.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        Instant::now() + self.wall_clock
    }
}

/// Whether a cooperative wall-clock deadline has passed. Host functions
/// check this at entry; see the module docs for the `wasmi` 0.40 epoch
/// limitation that makes the deadline cooperative rather than preemptive.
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
    use wasmi::{Linker, Module, Store};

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
        let engine = wasmi::Engine::new(&WasmLimits::server().engine_config());
        // Two memories (multi-memory proposal, disabled in engine_config).
        let mut multi = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        multi.extend_from_slice(&[5, 5, 2, 0, 1, 0, 1]);
        assert!(
            Module::new(&engine, &multi).is_err(),
            "multi-memory module must be rejected"
        );
        // Memory64 (limits flag 0x04): no wasmi 0.40 toggle exists, so the
        // proposal must already fail validation/translation.
        let mut mem64 = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        mem64.extend_from_slice(&[5, 3, 1, 4, 1]);
        assert!(
            Module::new(&engine, &mem64).is_err(),
            "memory64 module must be rejected by wasmi 0.40"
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
        let engine = wasmi::Engine::new(&limits.engine_config());
        let module = Module::new(&engine, &echo_test_wasm()).unwrap();
        let mut linker = Linker::<()>::new(&engine);
        linker
            .func_wrap(
                "radbyte",
                "write_echo",
                |mut caller: Caller<'_, ()>, ptr: i32, max_len: i32| -> i32 {
                    write_guest_str(&mut caller, ptr, max_len, "radbyte")
                },
            )
            .unwrap();
        linker
            .func_wrap(
                "radbyte",
                "read_echo",
                |mut caller: Caller<'_, ()>, ptr: i32, len: i32| -> i32 {
                    match read_guest_str(&mut caller, ptr, len).as_deref() {
                        Some("hi") => 2,
                        _ => -1,
                    }
                },
            )
            .unwrap();

        let mut store = Store::new(&engine, ());
        store.set_fuel(limits.fuel_per_hook).unwrap();
        let pre = linker.instantiate(&mut store, &module).unwrap();
        let instance = pre.start(&mut store).unwrap();
        let run = instance.get_typed_func::<i32, i32>(&store, "run").unwrap();
        assert_eq!(run.call(&mut store, 0).unwrap(), 7 + 2);

        let mem = instance.get_memory(&store, "memory").unwrap();
        let mut buf = [0u8; 7];
        mem.read(&store, 32, &mut buf).unwrap();
        assert_eq!(&buf, b"radbyte");
    }
}
