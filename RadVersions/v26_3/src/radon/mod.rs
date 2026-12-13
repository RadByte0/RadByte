//! Fuel-metered WASM & native [`ServerRadon`] host for `RadServer`.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use radon_abi::wasm::{ACTION_ALLOW, ACTION_CANCEL};

// `ServerRadon`/`ServerPlayerContext`/`ServerCommandAction`/
// `ServerEventResult` moved here from the former `RadAPI` crate
// (`v1/mod.rs`) in Stage 1b of the RadON consolidation; they are
// `RadServer`-host-specific, so they live with this version-library
// host instead of the zero-dependency `radon-abi` crate. They stay
// `pub` in this module so `crate::radon::{...}` usages are unchanged.

/// Decision returned by a cancellable `RadServer` event hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerEventResult {
    /// Allow the action to proceed normally.
    Allow,
    /// Cancel the action.
    Cancel,
}

/// Snapshot of a player passed to [`ServerRadon`] hooks.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerPlayerContext {
    /// Server-assigned entity ID.
    pub entity_id: i32,
    /// Player username.
    pub username: String,
    /// World X coordinate.
    pub x: f64,
    /// World Y coordinate.
    pub y: f64,
    /// World Z coordinate.
    pub z: f64,
    /// Current health (`0.0..=20.0`).
    pub hp: f32,
}

/// Imperative server manipulation action requested by a [`ServerRadon`].
#[derive(Debug, Clone, PartialEq)]
pub enum ServerCommandAction {
    /// Broadcast a system chat message to all players.
    BroadcastChat(String),
    /// Send a system chat message to a specific player.
    SendMessage {
        /// Target player entity ID.
        entity_id: i32,
        /// Message text.
        message: String,
    },
    /// Teleport a player to `(x, y, z)`.
    TeleportPlayer {
        /// Target player entity ID.
        entity_id: i32,
        /// Target X coordinate.
        x: f64,
        /// Target Y coordinate.
        y: f64,
        /// Target Z coordinate.
        z: f64,
    },
    /// Set a block in the world.
    SetBlock {
        /// Block X coordinate.
        x: i32,
        /// Block Y coordinate.
        y: i32,
        /// Block Z coordinate.
        z: i32,
        /// Block state ID.
        state_id: u16,
    },
    /// Disconnect a player with a reason.
    KickPlayer {
        /// Target player entity ID.
        entity_id: i32,
        /// Disconnect reason.
        reason: String,
    },
}

/// Trait implemented by native `RadServer` extensions (Radons).
pub trait ServerRadon: Send + Sync {
    /// Unique radon name.
    fn name(&self) -> &str;

    /// Radon version string.
    fn version(&self) -> &str;

    /// Called when a player finishes joining `RadServer`.
    fn on_player_join(
        &self,
        _player: &ServerPlayerContext,
        _actions: &mut Vec<ServerCommandAction>,
    ) {
    }

    /// Called when a player disconnects from `RadServer`.
    fn on_player_quit(
        &self,
        _player: &ServerPlayerContext,
        _actions: &mut Vec<ServerCommandAction>,
    ) {
    }

    /// Called when a player sends a chat message.
    fn on_player_chat(
        &self,
        _player: &ServerPlayerContext,
        _message: &str,
        _actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        ServerEventResult::Allow
    }

    /// Called before a player breaks a block at `(x, y, z)`.
    fn on_block_break(
        &self,
        _player: &ServerPlayerContext,
        _x: i32,
        _y: i32,
        _z: i32,
        _state_id: u16,
        _actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        ServerEventResult::Allow
    }

    /// Called before a player places a block at `(x, y, z)`.
    fn on_block_place(
        &self,
        _player: &ServerPlayerContext,
        _x: i32,
        _y: i32,
        _z: i32,
        _state_id: u16,
        _actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        ServerEventResult::Allow
    }

    /// Called before a player takes damage.
    fn on_player_damage(
        &self,
        _player: &ServerPlayerContext,
        _amount: f32,
        _actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        ServerEventResult::Allow
    }

    /// Called once per server tick (`20 TPS`).
    fn on_server_tick(&self, _tick: u64, _actions: &mut Vec<ServerCommandAction>) {}
}
use rad_core::registry_provider::RegistryProvider;
use rad_core::wasm_host::{
    WasmLimits, WasmResourceLimiter, WorldgenHostState, build_worldgen_linker, call_worldgen_chunk,
    prepare_hook_store, probe_worldgen_module, read_guest_str, write_guest_str,
};
use tracing::{info, warn};
use wasmtime::{Caller, Engine, Linker, Module, Store};

use crate::registries::Version26_3Registries;

/// Shared sandbox limits live in `rad_core::wasm_host` (single source of
/// truth shared with the proxy host).
/// Maximum `.wasm` file size accepted by the loader (`32 MiB`). Checked via
/// file metadata before the file is read into memory.
const WASM_MAX_FILE_BYTES: u64 = rad_core::wasm_host::MAX_WASM_FILE_BYTES;
/// Maximum `radonfigs/<name>.toml` size read into memory (`64 KiB`).
const RADON_CONFIG_MAX_BYTES: u64 = 64 * 1024;
/// Maximum host actions a single `.wasm` hook invocation may queue.
/// Further actions are silently dropped (no trap), matching fuel-exhaustion
/// semantics so a misbehaving guest cannot grow host memory unboundedly.
const MAX_ACTIONS_PER_HOOK: usize = 64;
/// Per-type sub-cap: broadcasts reach every player, so they are limited tighter.
const MAX_BROADCASTS_PER_HOOK: usize = 4;
/// Horizontal world limit for guest-supplied coordinates (`max-world-size`
/// default; vanilla world border radius).
const MAX_WORLD_XZ: f64 = 29_999_984.0;
/// Lowest buildable Y for this version, from the version descriptor.
const MIN_WORLD_Y: f64 = rad_version::MC_26_3.capabilities.min_world_y as f64;
/// Exclusive upper Y bound (`min_world_y + world_height`, e.g. `-64 + 384 = 320`).
const MAX_WORLD_Y_EXCLUSIVE: f64 =
    MIN_WORLD_Y + rad_version::MC_26_3.capabilities.world_height as f64;

/// Whether guest-supplied teleport coordinates are finite and in world range.
fn is_valid_teleport_coords(x: f64, y: f64, z: f64) -> bool {
    x.is_finite()
        && y.is_finite()
        && z.is_finite()
        && x.abs() <= MAX_WORLD_XZ
        && z.abs() <= MAX_WORLD_XZ
        && (MIN_WORLD_Y..MAX_WORLD_Y_EXCLUSIVE).contains(&y)
}

/// Whether guest-supplied block coordinates are in world range.
/// NOTE: whether the target chunk is loaded is checked at action execution
/// time in `net/mod.rs::execute_radon_actions` (the host has no world access).
fn is_valid_block_coords(x: i32, y: i32, z: i32) -> bool {
    i64::from(x).abs() <= MAX_WORLD_XZ as i64
        && i64::from(z).abs() <= MAX_WORLD_XZ as i64
        && y >= MIN_WORLD_Y as i32
        && i64::from(y) < MAX_WORLD_Y_EXCLUSIVE as i64
}

/// Whether the Overworld chunk containing `(x, z)` is present in `loaded`
/// (plan item 1.10). `net/mod.rs::execute_radon_actions` applies this
/// guard so a radon `SetBlock` cannot force generation of arbitrary far
/// chunks; unit-tested below at this logic level.
pub(crate) fn radon_set_block_chunk_loaded(
    loaded: &rustc_hash::FxHashSet<(crate::world::worldgen::DimensionId, i32, i32)>,
    x: i32,
    z: i32,
) -> bool {
    loaded.contains(&(
        crate::world::worldgen::DimensionId::Overworld,
        x.div_euclid(16),
        z.div_euclid(16),
    ))
}

/// Whether a `radonfigs/<name>.toml` string opts this radon into
/// fail-closed hooks (shared line scan in `rad_core::wasm_host`).
fn config_requests_fail_closed(config: &str) -> bool {
    rad_core::wasm_host::config_requests_fail_closed(config)
}

/// Fail-closed is opt-in per radon (its radonfig key) or globally (the
/// env var); the default remains fail-open for backwards compatibility.
fn radon_fail_closed(config: &str) -> bool {
    config_requests_fail_closed(config) || rad_core::wasm_host::env_requests_fail_closed()
}

/// A guest action capability, gated per-radon by the `capabilities` key in
/// its radonfig (plan item 3.3; parsed from the TOML string like
/// `fail_closed_hooks`, so no ABI/manifest schema change is needed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RadonCapability {
    /// `rad_send_chat`.
    Chat,
    /// `rad_broadcast_chat` (also granted by `chat` when declared).
    Broadcast,
    /// `rad_teleport_player`.
    Teleport,
    /// `rad_set_block`.
    WorldWrite,
}

/// Per-radon capability set parsed from
/// `capabilities = ["chat", "teleport", "world_write", ...]` in the
/// radonfig string. Unknown names are ignored (forward compatibility).
///
/// Migration default: when a radon declares **no** `capabilities` key at
/// all, legacy full access is assumed (with a one-time load warning) so
/// existing radons keep working; when the key is present (even empty,
/// `capabilities = []`), only the listed capabilities are granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CapabilitySet {
    declared: bool,
    chat: bool,
    broadcast: bool,
    teleport: bool,
    world_write: bool,
}

impl CapabilitySet {
    fn parse(config: &str) -> Self {
        let Some(raw) = rad_core::wasm_host::config_line_value(config, "capabilities") else {
            return Self {
                declared: false,
                chat: true,
                broadcast: true,
                teleport: true,
                world_write: true,
            };
        };
        let mut set = Self {
            declared: true,
            chat: false,
            broadcast: false,
            teleport: false,
            world_write: false,
        };
        let inner = raw.trim().trim_start_matches('[').trim_end_matches(']');
        for token in inner.split(',') {
            match token.trim().trim_matches('"') {
                "chat" => set.chat = true,
                "broadcast" => set.broadcast = true,
                "teleport" => set.teleport = true,
                "world_write" | "set_block" => set.world_write = true,
                _ => {}
            }
        }
        set
    }

    fn allows(&self, capability: RadonCapability) -> bool {
        if !self.declared {
            return true;
        }
        match capability {
            RadonCapability::Chat => self.chat,
            RadonCapability::Broadcast => self.broadcast || self.chat,
            RadonCapability::Teleport => self.teleport,
            RadonCapability::WorldWrite => self.world_write,
        }
    }
}

/// Per-invocation host state exposed to a `.wasm` server radon.
/// A fresh state is built for every hook invocation
/// (`build_store_and_instance`), so the action budget below naturally
/// resets per hook call.
struct WasmServerState {
    name: String,
    entity_id: i32,
    username: String,
    config: String,
    actions: Vec<ServerCommandAction>,
    broadcast_count: usize,
    budget_warned: bool,
    coords_warned: bool,
    capability_warned: bool,
    state_warned: bool,
    /// Registries for `rad_set_block` state validation, when threaded in
    /// via [`WasmServerRadon::with_registries`]; `None` keeps the legacy
    /// path (u16 range check only, with `execute_radon_actions` in
    /// `net/mod.rs` as the unconditional registry backstop).
    registries: Option<Arc<Version26_3Registries>>,
    capabilities: CapabilitySet,
    /// Wasmtime resource limiter for this hook's store (see
    /// `rad_core::wasm_host`); the wall-clock budget is enforced with an
    /// epoch deadline on the store, not a field here.
    resource_limiter: WasmResourceLimiter,
}

impl WasmServerState {
    /// Queues a host action if the per-hook budget allows it. Excess
    /// actions are dropped (returns `false`) without trapping the guest.
    fn push_action(&mut self, action: ServerCommandAction) -> bool {
        let is_broadcast = matches!(action, ServerCommandAction::BroadcastChat(_));
        if self.actions.len() >= MAX_ACTIONS_PER_HOOK
            || (is_broadcast && self.broadcast_count >= MAX_BROADCASTS_PER_HOOK)
        {
            if !self.budget_warned {
                warn!(
                    radon = %self.name,
                    actions = self.actions.len(),
                    broadcasts = self.broadcast_count,
                    "wasm radon exceeded per-hook action budget; dropping excess actions"
                );
                self.budget_warned = true;
            }
            return false;
        }
        if is_broadcast {
            self.broadcast_count += 1;
        }
        self.actions.push(action);
        true
    }

    /// Whether the guest may perform `capability` under its declared
    /// capability set; logs a drop at most once per hook invocation.
    fn permits(&mut self, capability: RadonCapability) -> bool {
        if self.capabilities.allows(capability) {
            return true;
        }
        if !self.capability_warned {
            warn!(
                radon = %self.name,
                capability = ?capability,
                "wasm radon attempted an action outside its declared capabilities; dropping action"
            );
            self.capability_warned = true;
        }
        false
    }

    /// Logs a rejected block-state drop at most once per hook invocation.
    fn warn_invalid_state_once(&mut self, state_id: i32) {
        if !self.state_warned {
            warn!(
                radon = %self.name,
                state_id,
                "wasm radon supplied an invalid block state_id; dropping set_block action"
            );
            self.state_warned = true;
        }
    }

    /// Logs a rejected-coordinate drop at most once per hook invocation.
    fn warn_invalid_coords_once(&mut self) {
        if !self.coords_warned {
            warn!(
                radon = %self.name,
                "wasm radon supplied out-of-range coordinates; dropping action"
            );
            self.coords_warned = true;
        }
    }
}

/// Sandboxed WebAssembly radon for `RadServer` (`wasmtime`, fuel-metered).
///
/// ## Host Functions (`"radbyte"` namespace)
/// - `rad_get_username(ptr: i32, max_len: i32) -> i32`
/// - `rad_get_config(ptr: i32, max_len: i32) -> i32`
/// - `rad_send_chat(ptr: i32, len: i32)`
/// - `rad_broadcast_chat(ptr: i32, len: i32)`
/// - `rad_teleport_player(x: f64, y: f64, z: f64)`
/// - `rad_set_block(x: i32, y: i32, z: i32, state_id: i32)`
///
/// Action host functions are gated by the per-radon `capabilities` list in
/// its radonfig (`["chat", "broadcast", "teleport", "world_write"]`); a
/// radon declaring no `capabilities` key keeps legacy full access. See
/// `CapabilitySet`. Read-only getters are not gated. The wall-clock budget
/// is enforced by the store's epoch deadline (see `rad_core::wasm_host`),
/// which traps guest code directly — host functions no longer check
/// deadlines cooperatively. `rad_set_block` drops invalid
/// state IDs instead of coercing them to air (see
/// [`WasmServerRadon::with_registries`]).
///
/// ## Exported WASM Hooks (all optional)
/// - `radon_on_player_join(entity_id: i32)`
/// - `radon_on_player_quit(entity_id: i32)`
/// - `radon_on_player_chat(entity_id: i32) -> i32` (`0` = Allow, `1` = Cancel)
/// - `radon_on_block_break(x: i32, y: i32, z: i32, state_id: i32) -> i32`
/// - `radon_on_block_place(x: i32, y: i32, z: i32, state_id: i32) -> i32`
/// - `radon_on_player_damage(entity_id: i32, amount: f32) -> i32`
/// - `radon_on_server_tick(tick: i64)`
pub struct WasmServerRadon {
    name: String,
    config: String,
    /// When `true`, a cancellable hook that traps, exhausts fuel, or
    /// fails to start cancels the event (`ServerEventResult::Cancel`)
    /// instead of allowing it; queued actions from a failed hook are
    /// always dropped. A hook the guest does not export is not an error
    /// and still allows. See [`radon_fail_closed`].
    fail_closed_hooks: bool,
    /// Capabilities declared in the radonfig (`capabilities = [...]`);
    /// undeclared radons keep legacy full access. See [`CapabilitySet`].
    capabilities: CapabilitySet,
    /// Optional registries used to validate `rad_set_block` state IDs at
    /// the host boundary (see [`Self::with_registries`]).
    registries: Option<Arc<Version26_3Registries>>,
    engine: Engine,
    /// `Arc`-shared so the same module can also register as a worldgen
    /// guest (the worldgen pool keys instances by `Arc::as_ptr` and the
    /// registry keeps the `Arc` alive for the manager's lifetime).
    module: Arc<Module>,
    /// Host-function linker built once at load (plan item 8.18);
    /// `instantiate` takes `&self`, so per-hook rebuilds (6 func_wrap
    /// registrations) were pure waste. Mirrors the proxy host.
    linker: Linker<WasmServerState>,
}

impl WasmServerRadon {
    /// Compiles a `.wasm` binary into a sandboxed [`WasmServerRadon`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_bytes(name: impl Into<String>, wasm_bytes: &[u8]) -> Result<Self, String> {
        Self::from_bytes_with_config(name, wasm_bytes, String::new())
    }

    /// Compiles a `.wasm` binary with an associated `radonfigs/<name>.toml` string.
    pub fn from_bytes_with_config(
        name: impl Into<String>,
        wasm_bytes: &[u8],
        config: String,
    ) -> Result<Self, String> {
        let engine = WasmLimits::server().engine().map_err(|e| e.to_string())?;
        Self::from_bytes_with_config_and_engine(name, wasm_bytes, config, engine)
    }

    /// Like [`Self::from_bytes_with_config`] but reuses `engine` instead of
    /// building (and epoch-registering) a fresh engine per module.
    /// [`ServerRadonManager`] loads every wasm radon through one shared
    /// engine: a wasmtime `Engine` is internally shared and cheap to clone.
    pub fn from_bytes_with_config_and_engine(
        name: impl Into<String>,
        wasm_bytes: &[u8],
        config: String,
        engine: Engine,
    ) -> Result<Self, String> {
        let name = name.into();
        let module = Module::new(&engine, wasm_bytes).map_err(|e| e.to_string())?;
        let linker = Self::build_linker(&engine);
        let fail_closed_hooks = radon_fail_closed(&config);
        let capabilities = CapabilitySet::parse(&config);
        if !capabilities.declared {
            warn!(
                radon = %name,
                "radon declares no capabilities in its radonfig; assuming legacy full access â€” \
                 declare `capabilities = [...]` to restrict guest actions"
            );
        }
        Ok(Self {
            name,
            config,
            fail_closed_hooks,
            capabilities,
            registries: None,
            engine,
            module: Arc::new(module),
            linker,
        })
    }

    /// Threads version registries into this radon so `rad_set_block`
    /// validates guest state IDs with `block_by_state` at the host
    /// boundary (invalid states are dropped with a once-per-hook warn
    /// instead of silently becoming air). Without registries only the
    /// `u16` range check runs here; `execute_radon_actions` in
    /// `net/mod.rs` re-validates unconditionally.
    #[must_use]
    pub fn with_registries(mut self, registries: Arc<Version26_3Registries>) -> Self {
        self.registries = Some(registries);
        self
    }

    fn build_linker(engine: &Engine) -> Linker<WasmServerState> {
        let mut linker = Linker::<WasmServerState>::new(engine);

        let _ = linker.func_wrap(
            "radbyte",
            "rad_get_username",
            |mut caller: Caller<'_, WasmServerState>, ptr: i32, max_len: i32| -> i32 {
                let s = caller.data().username.clone();
                write_guest_str(&mut caller, ptr, max_len, &s)
            },
        );

        let _ = linker.func_wrap(
            "radbyte",
            "rad_get_config",
            |mut caller: Caller<'_, WasmServerState>, ptr: i32, max_len: i32| -> i32 {
                let s = caller.data().config.clone();
                write_guest_str(&mut caller, ptr, max_len, &s)
            },
        );

        // Action host functions: no cooperative deadline checks — the
        // store's epoch deadline traps guest code before it can keep
        // calling host functions past the wall-clock budget, and the trap
        // flows through the existing fail-closed handling (queued actions
        // dropped, opted-in radons cancel cancellable hooks).
        // Capability/coordinate/state drops stay silent drops, as before.
        let _ = linker.func_wrap(
            "radbyte",
            "rad_send_chat",
            |mut caller: Caller<'_, WasmServerState>, ptr: i32, len: i32| {
                if !caller.data_mut().permits(RadonCapability::Chat) {
                    return;
                }
                if let Some(msg) = read_guest_str(&mut caller, ptr, len) {
                    let eid = caller.data().entity_id;
                    caller
                        .data_mut()
                        .push_action(ServerCommandAction::SendMessage {
                            entity_id: eid,
                            message: msg,
                        });
                }
            },
        );

        let _ = linker.func_wrap(
            "radbyte",
            "rad_broadcast_chat",
            |mut caller: Caller<'_, WasmServerState>, ptr: i32, len: i32| {
                if !caller.data_mut().permits(RadonCapability::Broadcast) {
                    return;
                }
                if let Some(msg) = read_guest_str(&mut caller, ptr, len) {
                    caller
                        .data_mut()
                        .push_action(ServerCommandAction::BroadcastChat(msg));
                }
            },
        );

        let _ = linker.func_wrap(
            "radbyte",
            "rad_teleport_player",
            |mut caller: Caller<'_, WasmServerState>, x: f64, y: f64, z: f64| {
                if !caller.data_mut().permits(RadonCapability::Teleport) {
                    return;
                }
                if !is_valid_teleport_coords(x, y, z) {
                    caller.data_mut().warn_invalid_coords_once();
                    return;
                }
                let eid = caller.data().entity_id;
                caller
                    .data_mut()
                    .push_action(ServerCommandAction::TeleportPlayer {
                        entity_id: eid,
                        x,
                        y,
                        z,
                    });
            },
        );

        let _ = linker.func_wrap(
            "radbyte",
            "rad_set_block",
            |mut caller: Caller<'_, WasmServerState>, x: i32, y: i32, z: i32, state_id: i32| {
                if !caller.data_mut().permits(RadonCapability::WorldWrite) {
                    return;
                }
                if !is_valid_block_coords(x, y, z) {
                    caller.data_mut().warn_invalid_coords_once();
                    return;
                }
                // Never silently coerce to air (the old `unwrap_or(0)`):
                // out-of-`u16`-range states are dropped, and when
                // registries are threaded in, states unknown to them
                // (`block_by_state` -> None) are dropped too.
                let valid_state = u16::try_from(state_id).ok().filter(|state| {
                    caller
                        .data()
                        .registries
                        .as_ref()
                        .is_none_or(|regs| regs.block_by_state_ref(*state).is_some())
                });
                let Some(state) = valid_state else {
                    caller.data_mut().warn_invalid_state_once(state_id);
                    return;
                };
                caller
                    .data_mut()
                    .push_action(ServerCommandAction::SetBlock {
                        x,
                        y,
                        z,
                        state_id: state,
                    });
            },
        );

        linker
    }

    /// Logs a hook failure at warn level when fail-closed is enabled
    /// (the failure is otherwise the historical silent fall-through).
    fn warn_hook_error(&self, hook: &str) {
        if self.fail_closed_hooks {
            warn!(
                radon = %self.name,
                hook,
                "wasm radon hook errored (fail-closed)"
            );
        }
    }

    /// Result for a cancellable hook that could not run: `Cancel` when
    /// fail-closed is opted in, `Allow` (historical behaviour) otherwise.
    fn hook_error_result(&self, hook: &str) -> ServerEventResult {
        self.warn_hook_error(hook);
        if self.fail_closed_hooks {
            ServerEventResult::Cancel
        } else {
            ServerEventResult::Allow
        }
    }

    fn build_store_and_instance(
        &self,
        entity_id: i32,
        username: String,
    ) -> Result<(Store<WasmServerState>, wasmtime::Instance), String> {
        let limits = WasmLimits::server();
        let mut store = Store::new(
            &self.engine,
            WasmServerState {
                name: self.name.clone(),
                entity_id,
                username,
                config: self.config.clone(),
                actions: Vec::new(),
                broadcast_count: 0,
                budget_warned: false,
                coords_warned: false,
                capability_warned: false,
                state_warned: false,
                registries: self.registries.clone(),
                capabilities: self.capabilities,
                resource_limiter: limits.resource_limiter(),
            },
        );
        store.limiter(|state| &mut state.resource_limiter);
        prepare_hook_store(&mut store, &limits).map_err(|e| e.to_string())?;

        // Fresh store + instance per hook on purpose (no pooling): the
        // compiled Module, Engine and Linker are cached on `self`, but
        // guest globals/memory must start pristine every hook and the
        // guest start section must run per invocation (wasmtime's
        // `instantiate` runs it, like wasmi's former `InstancePre::start`).
        // See `rad_core::wasm_host`.
        let instance = self
            .linker
            .instantiate(&mut store, &self.module)
            .map_err(|e| e.to_string())?;
        Ok((store, instance))
    }
}

impl ServerRadon for WasmServerRadon {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        "wasm-v3"
    }

    fn on_player_join(&self, player: &ServerPlayerContext, actions: &mut Vec<ServerCommandAction>) {
        // Non-cancellable hook: there is no Deny channel, so fail-closed
        // here means the hook's queued actions are dropped (already the
        // behaviour on error) plus a warn log. See hook_error_result for
        // the cancellable hooks.
        let Ok((mut store, instance)) =
            self.build_store_and_instance(player.entity_id, player.username.clone())
        else {
            self.warn_hook_error("radon_on_player_join");
            return;
        };
        if let Some(func) = instance.get_func(&mut store, "radon_on_player_join") {
            match func.typed::<i32, ()>(&store) {
                Ok(typed) => match typed.call(&mut store, player.entity_id) {
                    Ok(()) => actions.extend(store.into_data().actions),
                    Err(_) => self.warn_hook_error("radon_on_player_join"),
                },
                Err(_) => self.warn_hook_error("radon_on_player_join"),
            }
        }
    }

    fn on_player_quit(&self, player: &ServerPlayerContext, actions: &mut Vec<ServerCommandAction>) {
        let Ok((mut store, instance)) =
            self.build_store_and_instance(player.entity_id, player.username.clone())
        else {
            self.warn_hook_error("radon_on_player_quit");
            return;
        };
        if let Some(func) = instance.get_func(&mut store, "radon_on_player_quit") {
            match func.typed::<i32, ()>(&store) {
                Ok(typed) => match typed.call(&mut store, player.entity_id) {
                    Ok(()) => actions.extend(store.into_data().actions),
                    Err(_) => self.warn_hook_error("radon_on_player_quit"),
                },
                Err(_) => self.warn_hook_error("radon_on_player_quit"),
            }
        }
    }

    fn on_player_chat(
        &self,
        player: &ServerPlayerContext,
        _message: &str,
        actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        let Ok((mut store, instance)) =
            self.build_store_and_instance(player.entity_id, player.username.clone())
        else {
            return self.hook_error_result("radon_on_player_chat");
        };
        let Some(func) = instance.get_func(&mut store, "radon_on_player_chat") else {
            return ServerEventResult::Allow;
        };
        let Ok(typed) = func.typed::<i32, i32>(&store) else {
            return self.hook_error_result("radon_on_player_chat");
        };
        match typed.call(&mut store, player.entity_id) {
            Ok(res) => {
                actions.extend(store.into_data().actions);
                if res == ACTION_CANCEL {
                    ServerEventResult::Cancel
                } else {
                    ServerEventResult::Allow
                }
            }
            Err(_) => self.hook_error_result("radon_on_player_chat"),
        }
    }

    fn on_block_break(
        &self,
        player: &ServerPlayerContext,
        x: i32,
        y: i32,
        z: i32,
        state_id: u16,
        actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        let Ok((mut store, instance)) =
            self.build_store_and_instance(player.entity_id, player.username.clone())
        else {
            return self.hook_error_result("radon_on_block_break");
        };
        let Some(func) = instance.get_func(&mut store, "radon_on_block_break") else {
            return ServerEventResult::Allow;
        };
        let Ok(typed) = func.typed::<(i32, i32, i32, i32), i32>(&store) else {
            return self.hook_error_result("radon_on_block_break");
        };
        match typed.call(&mut store, (x, y, z, i32::from(state_id))) {
            Ok(res) => {
                actions.extend(store.into_data().actions);
                if res == ACTION_CANCEL {
                    ServerEventResult::Cancel
                } else {
                    ServerEventResult::Allow
                }
            }
            Err(_) => self.hook_error_result("radon_on_block_break"),
        }
    }

    fn on_block_place(
        &self,
        player: &ServerPlayerContext,
        x: i32,
        y: i32,
        z: i32,
        state_id: u16,
        actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        let Ok((mut store, instance)) =
            self.build_store_and_instance(player.entity_id, player.username.clone())
        else {
            return self.hook_error_result("radon_on_block_place");
        };
        let Some(func) = instance.get_func(&mut store, "radon_on_block_place") else {
            return ServerEventResult::Allow;
        };
        let Ok(typed) = func.typed::<(i32, i32, i32, i32), i32>(&store) else {
            return self.hook_error_result("radon_on_block_place");
        };
        match typed.call(&mut store, (x, y, z, i32::from(state_id))) {
            Ok(res) => {
                actions.extend(store.into_data().actions);
                if res == ACTION_CANCEL {
                    ServerEventResult::Cancel
                } else {
                    ServerEventResult::Allow
                }
            }
            Err(_) => self.hook_error_result("radon_on_block_place"),
        }
    }

    fn on_player_damage(
        &self,
        player: &ServerPlayerContext,
        amount: f32,
        actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        let Ok((mut store, instance)) =
            self.build_store_and_instance(player.entity_id, player.username.clone())
        else {
            return self.hook_error_result("radon_on_player_damage");
        };
        let Some(func) = instance.get_func(&mut store, "radon_on_player_damage") else {
            return ServerEventResult::Allow;
        };
        let Ok(typed) = func.typed::<(i32, f32), i32>(&store) else {
            return self.hook_error_result("radon_on_player_damage");
        };
        match typed.call(&mut store, (player.entity_id, amount)) {
            Ok(res) => {
                actions.extend(store.into_data().actions);
                if res == ACTION_CANCEL {
                    ServerEventResult::Cancel
                } else {
                    ServerEventResult::Allow
                }
            }
            Err(_) => self.hook_error_result("radon_on_player_damage"),
        }
    }

    fn on_server_tick(&self, tick: u64, actions: &mut Vec<ServerCommandAction>) {
        let Ok((mut store, instance)) = self.build_store_and_instance(0, String::new()) else {
            self.warn_hook_error("radon_on_server_tick");
            return;
        };
        if let Some(func) = instance.get_func(&mut store, "radon_on_server_tick") {
            match func.typed::<i64, ()>(&store) {
                Ok(typed) => match typed.call(&mut store, tick as i64) {
                    Ok(()) => actions.extend(store.into_data().actions),
                    Err(_) => self.warn_hook_error("radon_on_server_tick"),
                },
                Err(_) => self.warn_hook_error("radon_on_server_tick"),
            }
        }
    }
}

/// One registered WASM worldgen guest: its compiled module plus the
/// minimal worldgen linker (only `rad_resolve_block`) and per-chunk
/// budgets. Instances themselves live in the thread-local pool in
/// `rad_core::wasm_host`, keyed by `Arc::as_ptr(module)`.
pub struct WorldgenGuestEntry {
    name: String,
    module: Arc<Module>,
    engine: Engine,
    linker: Linker<WorldgenHostState>,
    limits: WasmLimits,
    /// Rate-limited failure logging: only the first trap/fuel/epoch
    /// failure per guest is warned (generation is parallel across many
    /// chunks, so per-chunk warns would flood the log).
    failure_warned: std::sync::atomic::AtomicBool,
}

/// Registry of WASM worldgen guests detected at load time.
///
/// A `.wasm` radon registers here when probing a throwaway instance
/// against the minimal worldgen linker shows the
/// `radon_worldgen_chunk` export (see
/// [`rad_core::wasm_host::probe_worldgen_module`]); the same file still
/// loads as a hook radon through the normal path. Generation tries
/// guests in registration order — the first filled buffer wins;
/// declines and failures fall through to the next guest, then to
/// vanilla.
#[derive(Default)]
pub struct WorldgenGuestRegistry {
    entries: std::sync::RwLock<Vec<Arc<WorldgenGuestEntry>>>,
    /// Warn-once latch for invalid block states in guest buffers
    /// (reported by the worldgen hook in `world/mod.rs`).
    invalid_warned: std::sync::atomic::AtomicBool,
}

impl WorldgenGuestRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether no worldgen guest is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of registered worldgen guests.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Probes `module` as a worldgen guest with the default worldgen
    /// budgets ([`WasmLimits::worldgen`]) and registers it on success.
    /// Returns whether the module registered. Modules without the
    /// chunk export are ordinary hook radons (`false`, no log);
    /// modules that export it but cannot instantiate against the
    /// minimal linker log a warning and stay hook-only.
    pub fn register_module(
        &self,
        name: impl Into<String>,
        module: Arc<Module>,
        engine: Engine,
    ) -> bool {
        self.register_module_with_limits(name, module, engine, WasmLimits::worldgen())
    }

    /// Like [`Self::register_module`] with explicit per-chunk budgets
    /// (used by tests to keep trapping guests prompt).
    pub fn register_module_with_limits(
        &self,
        name: impl Into<String>,
        module: Arc<Module>,
        engine: Engine,
        limits: WasmLimits,
    ) -> bool {
        let name = name.into();
        let linker = build_worldgen_linker(&engine);
        match probe_worldgen_module(&module, &engine, &linker, &limits) {
            Ok(true) => {
                self.entries
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(Arc::new(WorldgenGuestEntry {
                        name,
                        module,
                        engine,
                        linker,
                        limits,
                        failure_warned: std::sync::atomic::AtomicBool::new(false),
                    }));
                // New module joins the pool keyspace: stale thread-local
                // pooled instances (and their retained module Arcs) from a
                // previous registry must be dropped on next checkout.
                rad_core::wasm_host::bump_worldgen_pool_epoch();
                true
            }
            Ok(false) => false,
            Err(reason) => {
                warn!(
                    radon = %name,
                    %reason,
                    "module exports radon_worldgen_chunk but is not registered as a worldgen guest"
                );
                false
            }
        }
    }

    /// Compiles `wasm_bytes` and registers the module as a worldgen
    /// guest with default budgets. Returns the one-guest registry on
    /// success, `None` when the module is not a usable worldgen guest
    /// (tests and embedding hosts).
    #[must_use]
    pub fn from_wasm_bytes(name: impl Into<String>, wasm_bytes: &[u8]) -> Option<Arc<Self>> {
        Self::from_wasm_bytes_with_limits(name, wasm_bytes, WasmLimits::worldgen())
    }

    /// Like [`Self::from_wasm_bytes`] with explicit per-chunk budgets.
    #[must_use]
    pub(crate) fn from_wasm_bytes_with_limits(
        name: impl Into<String>,
        wasm_bytes: &[u8],
        limits: WasmLimits,
    ) -> Option<Arc<Self>> {
        let engine = limits.engine().ok()?;
        let module = Arc::new(Module::new(&engine, wasm_bytes).ok()?);
        let registry = Arc::new(Self::new());
        registry
            .register_module_with_limits(name, module, engine, limits)
            .then_some(registry)
    }

    /// Asks each registered guest for one chunk column, in
    /// registration order. Returns the first filled buffer; `None`
    /// when every guest declines or fails (the caller keeps vanilla).
    /// Failures warn once per guest (see [`WorldgenGuestEntry`]).
    #[allow(clippy::too_many_arguments)]
    pub fn generate_chunk_blocks(
        &self,
        provider: Arc<dyn RegistryProvider>,
        cx: i32,
        cz: i32,
        seed: i64,
        dimension: i32,
        min_y: i32,
        height: i32,
    ) -> Option<Vec<u16>> {
        let entries: Vec<Arc<WorldgenGuestEntry>> = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for entry in &entries {
            match call_worldgen_chunk(
                &entry.module,
                &entry.engine,
                &entry.linker,
                provider.clone(),
                &entry.limits,
                cx,
                cz,
                seed,
                dimension,
                min_y,
                height,
            ) {
                Ok(Some(blocks)) => return Some(blocks),
                Ok(None) => {}
                Err(reason) => {
                    if !entry
                        .failure_warned
                        .swap(true, std::sync::atomic::Ordering::Relaxed)
                    {
                        warn!(
                            radon = %entry.name,
                            cx, cz, dimension,
                            %reason,
                            "worldgen guest failed; keeping vanilla chunk (further failures for this guest are not logged)"
                        );
                    }
                }
            }
        }
        None
    }

    /// Warns once per registry that a guest buffer contained a block
    /// state unknown to the registries (the whole chunk is declined).
    pub(crate) fn note_invalid_blocks(&self, cx: i32, cz: i32, state: u16) {
        if !self
            .invalid_warned
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            warn!(
                cx,
                cz,
                state,
                "worldgen guest buffer contains an invalid block state; declining the whole chunk (further invalid buffers are not logged)"
            );
        }
    }
}

/// Loading policy for `.radon` packages (Stage 2c).
///
/// Default is fail-closed for native payloads: `allow_native_radons` is
/// `false` and there are no trusted keys, so [`ServerRadonManager::load_dir`]
/// (which uses the default policy) never loads a native payload. Wasm
/// payloads inside `.radon` packages load under the historical policy
/// (unsigned v1/v2 wasm packages warn and load; a *signed* wasm package
/// whose signature does not verify is rejected).
#[derive(Debug, Clone, Default)]
pub struct RadonLoadPolicy {
    /// Master switch for native (in-process) `.radon` payloads.
    pub allow_native_radons: bool,
    /// Trusted Ed25519 signers as `(signer_key_id, public_key)` pairs.
    pub trusted_radon_keys: Vec<(String, [u8; 32])>,
}

impl RadonLoadPolicy {
    /// Builds a policy from explicit parts.
    #[must_use]
    pub fn new(allow_native_radons: bool, trusted_radon_keys: Vec<(String, [u8; 32])>) -> Self {
        Self {
            allow_native_radons,
            trusted_radon_keys,
        }
    }

    /// Builds the policy from the validated server configuration.
    #[must_use]
    pub fn from_config(config: &crate::config::ServerConfig) -> Self {
        Self {
            allow_native_radons: config.allow_native_radons,
            trusted_radon_keys: config.trusted_radon_keys.clone(),
        }
    }
}

/// Native guest ABI v1 (signed native `.radon` payloads only).
///
/// A native guest is a shared library exporting:
/// - `radon_native_init(host_vtable: *const RadonHostVTable, host: RadonHostHandle) -> i32`
///   (`extern "C-unwind"`; called once at load; `0` = ok). The guest
///   stores the vtable/handle and may call host functions
///   (`send_chat`, `kick_player`, `read_radonfig`, `log`, ...) through
///   them during hooks. `send_chat` with a non-empty player maps to the
///   current hook's entity (MVP simplification; there is no name lookup).
/// - Optional hook exports mirroring the wasm guest names with scalar
///   signatures: `radon_on_player_join(i32)`, `radon_on_player_quit(i32)`,
///   `radon_on_player_chat(i32) -> i32`,
///   `radon_on_block_break(i32, i32, i32, i32) -> i32`,
///   `radon_on_block_place(i32, i32, i32, i32) -> i32`,
///   `radon_on_player_damage(i32, f32) -> i32`,
///   `radon_on_server_tick(i64)`. Return `1` cancels cancellable hooks
///   (same `ACTION_CANCEL` convention as wasm guests).
///
/// ## Panic isolation (mechanism and limits)
/// Two layers. (1) Guests are **required** to wrap each hook body in
/// their own `catch_unwind` and, for cancellable hooks, return
/// [`NATIVE_HOOK_PANICKED_CODE`] on panic (void hooks just swallow):
/// on Windows/MSVC a panic in a separately built cdylib aborts with
/// "Rust cannot catch foreign exceptions" *before* unwinding reaches
/// the host — cross-DLL unwinding does not reach a host
/// `catch_unwind` there (verified by the fixture test). (2) The host
/// additionally wraps every guest call in `catch_unwind`, which does
/// catch unwinding where it crosses (ELF targets, same-binary static
/// guests) and guards the init handshake. A plain `extern "C"` Rust
/// guest without the guest-side wrap aborts the process on panic, and
/// C/C++ exceptions are never caught. Native guests run in-process
/// with the server's privileges — the signature/allowlist gate is the
/// trust decision, not a sandbox. Guests must also be thread-safe:
/// unlike wasm guests (fresh instance per hook), native hooks share
/// guest statics and may run concurrently.
/// MVP scope cut: the standard `RadonHostVTable` has no teleport /
/// set-block host functions, so native guests cannot queue
/// `TeleportPlayer`/`SetBlock` actions yet.
/// Return code a native guest's cancellable hook returns when its own
/// `catch_unwind` caught a panic (see the ABI panic-isolation docs).
/// The host treats it exactly like a caught panic: queued actions are
/// dropped and the fail-open/fail-closed policy applies.
pub const NATIVE_HOOK_PANICKED_CODE: i32 = i32::MIN;

type NativeInitFn = unsafe extern "C-unwind" fn(
    *const radon_abi::host::RadonHostVTable,
    radon_abi::host::RadonHostHandle,
) -> i32;
type NativeEntityHookFn = unsafe extern "C-unwind" fn(i32);
type NativeChatHookFn = unsafe extern "C-unwind" fn(i32) -> i32;
type NativeBlockHookFn = unsafe extern "C-unwind" fn(i32, i32, i32, i32) -> i32;
type NativeDamageHookFn = unsafe extern "C-unwind" fn(i32, f32) -> i32;
type NativeTickHookFn = unsafe extern "C-unwind" fn(i64);

/// Immutable per-radon state behind the native host vtable handle: the radon
/// name and its radonfig. Mutable per-call state lives in [`NATIVE_CALL`], so
/// concurrent player hooks never share entity ids or action buffers. The
/// `Box` heap allocation is stable for the radon's lifetime, so its address
/// is a valid `RadonHostHandle` pointer while the library is loaded.
struct NativeServerState {
    name: String,
    config: String,
}

/// Mutable state for one native hook invocation on the current thread.
struct NativeCallContext {
    entity_id: i32,
    actions: Vec<ServerCommandAction>,
    broadcast_count: usize,
    warned: bool,
}

impl NativeCallContext {
    fn push_action(&mut self, name: &str, action: ServerCommandAction) {
        let is_broadcast = matches!(action, ServerCommandAction::BroadcastChat(_));
        if self.actions.len() >= MAX_ACTIONS_PER_HOOK
            || (is_broadcast && self.broadcast_count >= MAX_BROADCASTS_PER_HOOK)
        {
            if !self.warned {
                warn!(
                    radon = %name,
                    "native radon exceeded per-hook action budget; dropping excess actions"
                );
                self.warned = true;
            }
            return;
        }
        if is_broadcast {
            self.broadcast_count += 1;
        }
        self.actions.push(action);
    }
}

thread_local! {
    /// Active native hook context on this thread. One per in-flight hook;
    /// nested calls restore the outer context when their guard drops.
    static NATIVE_CALL: std::cell::RefCell<Option<NativeCallContext>> =
        const { std::cell::RefCell::new(None) };
}

/// RAII guard installing a fresh [`NativeCallContext`] for one hook call.
/// Dropping it (including while unwinding a guest panic) removes the
/// context, so a failed hook can never leak actions into a later call.
struct NativeCallGuard {
    previous: Option<NativeCallContext>,
}

impl NativeCallGuard {
    fn enter(entity_id: i32) -> Self {
        let previous = NATIVE_CALL.with(|slot| {
            slot.borrow_mut().replace(NativeCallContext {
                entity_id,
                actions: Vec::new(),
                broadcast_count: 0,
                warned: false,
            })
        });
        Self { previous }
    }

    fn take_actions(self) -> Vec<ServerCommandAction> {
        NATIVE_CALL.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .map_or_else(Vec::new, |ctx| std::mem::take(&mut ctx.actions))
        })
    }
}

impl Drop for NativeCallGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        NATIVE_CALL.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Runs `f` against this thread's active native call context, if any.
/// Host functions called outside a hook (e.g. during `radon_native_init`)
/// have no context and their stateful effects are dropped.
fn with_native_call<R>(f: impl FnOnce(&mut NativeCallContext) -> R) -> Option<R> {
    NATIVE_CALL.with(|slot| slot.borrow_mut().as_mut().map(f))
}

fn native_state(host: radon_abi::host::RadonHostHandle) -> Option<&'static NativeServerState> {
    if host.ptr.is_null() {
        return None;
    }
    let state = host.ptr.cast::<NativeServerState>();
    // SAFETY: the handle is only ever minted by `NativeServerRadon::load`
    // pointing at its own boxed state, which outlives the library.
    Some(unsafe { &*state })
}

unsafe extern "C" fn native_host_send_chat(
    host: radon_abi::host::RadonHostHandle,
    player: radon_abi::host::RadonStrView,
    msg: radon_abi::host::RadonStrView,
) {
    let player = unsafe { player.as_str() }.to_owned();
    let msg = unsafe { msg.as_str() }.to_owned();
    let Some(state) = native_state(host) else {
        return;
    };
    let _ = with_native_call(|ctx| {
        if player.is_empty() {
            ctx.push_action(&state.name, ServerCommandAction::BroadcastChat(msg));
        } else {
            let entity_id = ctx.entity_id;
            ctx.push_action(
                &state.name,
                ServerCommandAction::SendMessage {
                    entity_id,
                    message: msg,
                },
            );
        }
    });
}

unsafe extern "C" fn native_host_kick_player(
    host: radon_abi::host::RadonHostHandle,
    _player: radon_abi::host::RadonStrView,
    reason: radon_abi::host::RadonStrView,
) {
    let reason = unsafe { reason.as_str() }.to_owned();
    let Some(state) = native_state(host) else {
        return;
    };
    let _ = with_native_call(|ctx| {
        let entity_id = ctx.entity_id;
        ctx.push_action(
            &state.name,
            ServerCommandAction::KickPlayer { entity_id, reason },
        );
    });
}

unsafe extern "C" fn native_host_read_radonfig(
    host: radon_abi::host::RadonHostHandle,
    _name: radon_abi::host::RadonStrView,
    out_ptr: *mut u8,
    out_cap: usize,
) -> usize {
    let Some(state) = native_state(host) else {
        return 0;
    };
    let bytes = state.config.as_bytes();
    let len = bytes.len().min(out_cap);
    if !out_ptr.is_null() && len > 0 {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, len) };
    }
    len
}

unsafe extern "C" fn native_host_log(
    host: radon_abi::host::RadonHostHandle,
    level: u8,
    msg: radon_abi::host::RadonStrView,
) {
    let msg = unsafe { msg.as_str() }.to_owned();
    let Some(state) = native_state(host) else {
        return;
    };
    let name = &state.name;
    match level {
        1 => warn!(radon = %name, "{}", msg),
        2 => tracing::error!(radon = %name, "{}", msg),
        _ => info!(radon = %name, "{}", msg),
    }
}

/// Creates `dir` (and parents). On Unix the directory is created with mode
/// `0o700` (and re-tightened if it already existed) so native shadow
/// libraries are only reachable by this user.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

/// Writes a native payload to a unique shadow file (`create_new`, the
/// `rad_core::logic_reload::prepare` pattern) and returns its path.
///
/// The file lives in a private `.radon-shadow` directory next to the
/// `radons/` directory (the process working directory, not the shared
/// system temp directory), so other users cannot plant or inspect native
/// code that this process will load.
fn write_native_shadow(payload: &[u8], radons_dir: &Path) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_SHADOW: AtomicU64 = AtomicU64::new(0);
    let work_dir = radons_dir.parent().unwrap_or(radons_dir);
    let dir = work_dir.join(".radon-shadow");
    create_private_dir(&dir)
        .map_err(|e| format!("failed to create native radon shadow dir: {e}"))?;
    let extension = std::env::consts::DLL_EXTENSION;
    for _ in 0..16 {
        let counter = NEXT_SHADOW.fetch_add(1, Ordering::Relaxed);
        let shadow = dir.join(format!(
            "rad_native_{}_{}.{}",
            std::process::id(),
            counter,
            extension
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&shadow)
        {
            Ok(mut file) => {
                let written = file
                    .write_all(payload)
                    .and_then(|()| file.flush())
                    .map_err(|e| format!("failed to write native radon shadow copy: {e}"));
                drop(file);
                if let Err(error) = written {
                    let _ = fs::remove_file(&shadow);
                    return Err(error);
                }
                return Ok(shadow);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed to create native radon shadow copy: {e}")),
        }
    }
    Err("failed to allocate a unique native radon shadow path".to_owned())
}

/// A signed native `.radon` payload loaded in-process (see the ABI docs
/// on the `Native*Fn` types above). Keeps the library and its shadow
/// file alive; dropping it unloads the library first, then removes the
/// shadow file.
pub struct NativeServerRadon {
    name: String,
    version_str: String,
    fail_closed_hooks: bool,
    library: Option<libloading::Library>,
    shadow: std::path::PathBuf,
    /// Kept alive (never read after init) so the `RadonHostHandle` pointer
    /// handed to the guest at `radon_native_init` stays valid for the
    /// library's lifetime.
    _host_state: Box<NativeServerState>,
    /// Kept alive (never read) so the pointer handed to the guest at
    /// `radon_native_init` stays valid for the library's lifetime.
    _host_vtable: Box<radon_abi::host::RadonHostVTable>,
    on_player_join: Option<NativeEntityHookFn>,
    on_player_quit: Option<NativeEntityHookFn>,
    on_player_chat: Option<NativeChatHookFn>,
    on_block_break: Option<NativeBlockHookFn>,
    on_block_place: Option<NativeBlockHookFn>,
    on_player_damage: Option<NativeDamageHookFn>,
    on_server_tick: Option<NativeTickHookFn>,
}

impl NativeServerRadon {
    /// Shadow-copies, loads, and initializes a verified native payload.
    /// Callers must apply the signature/allowlist policy first (see
    /// `load_radon_package_file`); this runs the payload's constructors
    /// and `radon_native_init`, i.e. trusted code execution by design.
    fn load(
        name: String,
        version_str: String,
        payload: &[u8],
        config: String,
        radons_dir: &Path,
    ) -> Result<Self, String> {
        let shadow = write_native_shadow(payload, radons_dir)?;
        // SAFETY: the caller verified the payload signature against the
        // trusted list and the native allowlist is enabled. Native
        // constructors run on load — this is trusted code by design.
        let load_result = unsafe { libloading::Library::new(&shadow) };
        let mut library = match load_result {
            Ok(library) => Some(library),
            Err(e) => {
                let _ = fs::remove_file(&shadow);
                return Err(format!("failed to load native radon library: {e}"));
            }
        };
        let lib = library.as_ref().expect("library present");
        // SAFETY: symbol types below mirror the documented native ABI v1;
        // the pointers are copied out and stay valid while `library` lives.
        let init: NativeInitFn = match unsafe { lib.get::<NativeInitFn>(b"radon_native_init\0") } {
            Ok(symbol) => *symbol,
            Err(e) => {
                drop(library.take());
                let _ = fs::remove_file(&shadow);
                return Err(format!("native radon missing radon_native_init: {e}"));
            }
        };
        macro_rules! hook {
            ($name:literal, $ty:ty) => {
                unsafe { lib.get::<$ty>($name).map(|s| *s).ok() }
            };
        }
        let on_player_join = hook!(b"radon_on_player_join\0", NativeEntityHookFn);
        let on_player_quit = hook!(b"radon_on_player_quit\0", NativeEntityHookFn);
        let on_player_chat = hook!(b"radon_on_player_chat\0", NativeChatHookFn);
        let on_block_break = hook!(b"radon_on_block_break\0", NativeBlockHookFn);
        let on_block_place = hook!(b"radon_on_block_place\0", NativeBlockHookFn);
        let on_player_damage = hook!(b"radon_on_player_damage\0", NativeDamageHookFn);
        let on_server_tick = hook!(b"radon_on_server_tick\0", NativeTickHookFn);

        let fail_closed_hooks = radon_fail_closed(&config);
        let host_state = Box::new(NativeServerState {
            name: name.clone(),
            config: config.clone(),
        });
        let host_vtable = Box::new(radon_abi::host::RadonHostVTable {
            struct_size: std::mem::size_of::<radon_abi::host::RadonHostVTable>() as u32,
            api_version: radon_abi::host::RADON_HOST_API_VERSION,
            capabilities: radon_abi::host::capabilities::SERVER,
            send_chat: Some(native_host_send_chat),
            kick_player: Some(native_host_kick_player),
            register_command: None,
            read_radonfig: Some(native_host_read_radonfig),
            log: Some(native_host_log),
        });
        let handle = radon_abi::host::RadonHostHandle {
            ptr: std::ptr::from_ref(&*host_state)
                .cast_mut()
                .cast::<std::ffi::c_void>(),
        };
        let init_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: vtable/state boxes are heap-stable and outlive the call.
            unsafe { init(std::ptr::from_ref(&*host_vtable), handle) }
        }));
        match init_result {
            Ok(0) => {}
            Ok(status) => {
                drop(library.take());
                let _ = fs::remove_file(&shadow);
                return Err(format!("native radon radon_native_init returned {status}"));
            }
            Err(_) => {
                drop(library.take());
                let _ = fs::remove_file(&shadow);
                return Err("native radon radon_native_init panicked".to_owned());
            }
        }
        Ok(Self {
            name,
            version_str,
            fail_closed_hooks,
            library,
            shadow,
            _host_state: host_state,
            _host_vtable: host_vtable,
            on_player_join,
            on_player_quit,
            on_player_chat,
            on_block_break,
            on_block_place,
            on_player_damage,
            on_server_tick,
        })
    }

    fn warn_hook_error(&self, hook: &str) {
        if self.fail_closed_hooks {
            warn!(radon = %self.name, hook, "native radon hook panicked (fail-closed)");
        }
    }

    fn hook_error_result(&self, hook: &str) -> ServerEventResult {
        self.warn_hook_error(hook);
        if self.fail_closed_hooks {
            ServerEventResult::Cancel
        } else {
            ServerEventResult::Allow
        }
    }
}

impl Drop for NativeServerRadon {
    fn drop(&mut self) {
        drop(self.library.take());
        let _ = fs::remove_file(&self.shadow);
    }
}

impl ServerRadon for NativeServerRadon {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        &self.version_str
    }

    fn on_player_join(&self, player: &ServerPlayerContext, actions: &mut Vec<ServerCommandAction>) {
        let Some(hook) = self.on_player_join else {
            return;
        };
        // SAFETY: guest ABI v1 scalar signature; see module ABI docs.
        let guard = NativeCallGuard::enter(player.entity_id);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            hook(player.entity_id)
        }));
        match result {
            Ok(()) => actions.extend(guard.take_actions()),
            Err(_) => {
                drop(guard);
                self.warn_hook_error("radon_on_player_join");
            }
        }
    }

    fn on_player_quit(&self, player: &ServerPlayerContext, actions: &mut Vec<ServerCommandAction>) {
        let Some(hook) = self.on_player_quit else {
            return;
        };
        let guard = NativeCallGuard::enter(player.entity_id);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            hook(player.entity_id)
        }));
        match result {
            Ok(()) => actions.extend(guard.take_actions()),
            Err(_) => {
                drop(guard);
                self.warn_hook_error("radon_on_player_quit");
            }
        }
    }

    fn on_player_chat(
        &self,
        player: &ServerPlayerContext,
        _message: &str,
        actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        let Some(hook) = self.on_player_chat else {
            return ServerEventResult::Allow;
        };
        let guard = NativeCallGuard::enter(player.entity_id);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            hook(player.entity_id)
        }));
        match result {
            Ok(res) if res == NATIVE_HOOK_PANICKED_CODE => {
                drop(guard);
                self.hook_error_result("radon_on_player_chat")
            }
            Ok(res) => {
                actions.extend(guard.take_actions());
                if res == ACTION_CANCEL {
                    ServerEventResult::Cancel
                } else {
                    ServerEventResult::Allow
                }
            }
            Err(_) => {
                drop(guard);
                self.hook_error_result("radon_on_player_chat")
            }
        }
    }

    fn on_block_break(
        &self,
        player: &ServerPlayerContext,
        x: i32,
        y: i32,
        z: i32,
        state_id: u16,
        actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        let Some(hook) = self.on_block_break else {
            return ServerEventResult::Allow;
        };
        let guard = NativeCallGuard::enter(player.entity_id);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            hook(x, y, z, i32::from(state_id))
        }));
        match result {
            Ok(res) if res == NATIVE_HOOK_PANICKED_CODE => {
                drop(guard);
                self.hook_error_result("radon_on_block_break")
            }
            Ok(res) => {
                actions.extend(guard.take_actions());
                if res == ACTION_CANCEL {
                    ServerEventResult::Cancel
                } else {
                    ServerEventResult::Allow
                }
            }
            Err(_) => {
                drop(guard);
                self.hook_error_result("radon_on_block_break")
            }
        }
    }

    fn on_block_place(
        &self,
        player: &ServerPlayerContext,
        x: i32,
        y: i32,
        z: i32,
        state_id: u16,
        actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        let Some(hook) = self.on_block_place else {
            return ServerEventResult::Allow;
        };
        let guard = NativeCallGuard::enter(player.entity_id);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            hook(x, y, z, i32::from(state_id))
        }));
        match result {
            Ok(res) if res == NATIVE_HOOK_PANICKED_CODE => {
                drop(guard);
                self.hook_error_result("radon_on_block_place")
            }
            Ok(res) => {
                actions.extend(guard.take_actions());
                if res == ACTION_CANCEL {
                    ServerEventResult::Cancel
                } else {
                    ServerEventResult::Allow
                }
            }
            Err(_) => {
                drop(guard);
                self.hook_error_result("radon_on_block_place")
            }
        }
    }

    fn on_player_damage(
        &self,
        player: &ServerPlayerContext,
        amount: f32,
        actions: &mut Vec<ServerCommandAction>,
    ) -> ServerEventResult {
        let Some(hook) = self.on_player_damage else {
            return ServerEventResult::Allow;
        };
        let guard = NativeCallGuard::enter(player.entity_id);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            hook(player.entity_id, amount)
        }));
        match result {
            Ok(res) if res == NATIVE_HOOK_PANICKED_CODE => {
                drop(guard);
                self.hook_error_result("radon_on_player_damage")
            }
            Ok(res) => {
                actions.extend(guard.take_actions());
                if res == ACTION_CANCEL {
                    ServerEventResult::Cancel
                } else {
                    ServerEventResult::Allow
                }
            }
            Err(_) => {
                drop(guard);
                self.hook_error_result("radon_on_player_damage")
            }
        }
    }

    fn on_server_tick(&self, tick: u64, actions: &mut Vec<ServerCommandAction>) {
        let Some(hook) = self.on_server_tick else {
            return;
        };
        let guard = NativeCallGuard::enter(0);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            hook(tick as i64)
        }));
        match result {
            Ok(()) => actions.extend(guard.take_actions()),
            Err(_) => {
                drop(guard);
                self.warn_hook_error("radon_on_server_tick");
            }
        }
    }
}

/// Registers a loaded wasm radon (worldgen probe + hook registration),
/// shared by the `*.wasm` scan and the `.radon` wasm-payload path.
fn register_loaded_wasm(mgr: &mut ServerRadonManager, name: &str, radon: WasmServerRadon) {
    if mgr
        .worldgen
        .register_module(name, Arc::clone(&radon.module), radon.engine.clone())
    {
        info!(radon = name, "registered WASM radon as worldgen guest");
    }
    info!(radon = name, "loaded WASM server radon");
    mgr.register(Arc::new(radon));
}

/// Whether `id` is a safe radon/package id (1..=64 bytes of ASCII
/// alphanumerics, `-`, `_`): no path separators, no `.`/`..`, no empty
/// string, so it can never escape the radons/radonfig directories.
fn is_safe_radon_id(id: &str) -> bool {
    radon_abi::package::validate_package_id(id).is_ok()
}

/// Reads `radonfigs/<name>.toml` next to the radons directory (the same
/// layout the `*.wasm` scan uses), defaulting to an empty string.
///
/// `name` is re-validated here even when it came from an already-decoded
/// package: it is also joined into a filesystem path, and callers may pass
/// arbitrary file stems. The file is read through a `64 KiB + 1` cap.
fn radon_config_for(dir: &Path, name: &str) -> String {
    if !is_safe_radon_id(name) {
        warn!(radon = %name, "ignoring radonfig for unsafe radon id");
        return String::new();
    }
    let config = dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("radonfigs")
        .join(format!("{name}.toml"));
    let Ok(file) = fs::File::open(&config) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    let mut reader = file.take(RADON_CONFIG_MAX_BYTES + 1);
    if let Err(e) = reader.read_to_end(&mut bytes) {
        warn!(path = %config.display(), error = %e, "failed to read radonfig; using empty config");
        return String::new();
    }
    if bytes.len() as u64 > RADON_CONFIG_MAX_BYTES {
        warn!(
            path = %config.display(),
            cap = RADON_CONFIG_MAX_BYTES,
            "radonfig exceeds the size cap; using empty config"
        );
        return String::new();
    }
    String::from_utf8(bytes).unwrap_or_default()
}

/// Loads one `.radon` package under `policy` (fail-closed for native):
/// compatibility first, then per-kind integrity/signature policy.
fn load_radon_package_file(
    mgr: &mut ServerRadonManager,
    path: &Path,
    dir: &Path,
    policy: &RadonLoadPolicy,
    engine: &Engine,
) {
    let bytes = match read_wasm_file_capped(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "skipping .radon server radon");
            return;
        }
    };
    let pkg = match radon_abi::package::RadonPackage::decode(&bytes) {
        Ok(pkg) => pkg,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "skipping malformed .radon package");
            return;
        }
    };
    if let Err(e) = pkg.check_compatibility(
        radon_abi::targets::SERVER,
        radon_abi::targets::SERVER,
        std::env::consts::OS,
        std::env::consts::ARCH,
    ) {
        warn!(path = %path.display(), radon = %pkg.id, error = %e, "skipping incompatible .radon package");
        return;
    }
    let name = if pkg.id.is_empty() {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("radon-package")
            .to_owned()
    } else {
        pkg.id.clone()
    };
    let config_str = radon_config_for(dir, &name);
    match pkg.payload_kind {
        radon_abi::package::PayloadKind::Wasm => {
            // Integrity policy (historical compat mode): v2 SHA must
            // match when present; a present signature must verify;
            // unsigned packages (v1 or v2) warn and load, as bare
            // `.wasm` files always have.
            if pkg.content_sha256.is_some()
                && let Err(e) = pkg.verify_content_sha256()
            {
                warn!(radon = %name, error = %e, "skipping .radon wasm package with mismatched content digest");
                return;
            }
            if pkg.signature.is_some() {
                if let Err(e) =
                    rad_core::wasm_host::verify_radon_signature(&pkg, &policy.trusted_radon_keys)
                {
                    warn!(radon = %name, error = %e, "skipping signed .radon wasm package that failed verification");
                    return;
                }
            } else {
                warn!(radon = %name, "loading unsigned radon package (wasm payloads keep historical allow-unsigned policy)");
            }
            match WasmServerRadon::from_bytes_with_config_and_engine(
                name.clone(),
                &pkg.payload,
                config_str,
                engine.clone(),
            ) {
                Ok(radon) => register_loaded_wasm(mgr, &name, radon),
                Err(e) => {
                    warn!(radon = %name, error = %e, "failed to load .radon wasm server radon")
                }
            }
        }
        radon_abi::package::PayloadKind::Native => {
            // Fail-closed gate: every condition must hold, in this order.
            if !policy.allow_native_radons {
                warn!(radon = %name, "skipping native radon package: allow_native_radons is false");
                return;
            }
            if pkg.format_version != radon_abi::package::RADON_PACKAGE_FORMAT_VERSION_V2 {
                warn!(radon = %name, "skipping native radon package: format v2 required for native payloads");
                return;
            }
            if pkg.target_os.is_empty() || pkg.target_arch.is_empty() {
                warn!(radon = %name, "skipping native radon package: target_os/target_arch must be set");
                return;
            }
            if let Err(e) =
                rad_core::wasm_host::verify_radon_package(&pkg, &policy.trusted_radon_keys)
            {
                warn!(radon = %name, error = %e, "skipping native radon package that failed signature verification");
                return;
            }
            match NativeServerRadon::load(
                name.clone(),
                pkg.version.clone(),
                &pkg.payload,
                config_str,
                dir,
            ) {
                Ok(radon) => {
                    info!(radon = %name, signer = %pkg.signer_key_id.as_deref().unwrap_or_default(), "loaded signed native server radon");
                    mgr.register(Arc::new(radon));
                }
                Err(e) => warn!(radon = %name, error = %e, "failed to load native server radon"),
            }
        }
    }
}

/// Manages all registered native and `.wasm` [`ServerRadon`] plugins.
#[derive(Default)]
pub struct ServerRadonManager {
    radons: Vec<Arc<dyn ServerRadon>>,
    /// Worldgen guests detected among the loaded `.wasm` radons
    /// (shared with `WorldState` at `ServerState` construction).
    worldgen: Arc<WorldgenGuestRegistry>,
    /// One wasmtime engine shared by every wasm radon loaded through this
    /// manager (`Engine` is internally shared and cheap to clone).
    /// Created on first use and epoch-registered exactly once.
    engine: std::sync::OnceLock<Engine>,
}

impl ServerRadonManager {
    /// Creates an empty manager.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The manager-wide wasm engine, constructed (and registered with the
    /// epoch ticker) on first use and cloned cheaply afterwards.
    fn wasm_engine(&self) -> Engine {
        self.engine
            .get_or_init(|| {
                WasmLimits::server()
                    .engine()
                    .expect("static server wasm engine configuration is valid")
            })
            .clone()
    }

    /// Loads `*.wasm` and `*.radon` server radons from `dir` if it
    /// exists, under the default deny-all-native policy.
    #[must_use]
    pub fn load_dir(dir: &Path) -> Self {
        Self::load_dir_with_policy(dir, &RadonLoadPolicy::default())
    }

    /// Loads `*.wasm` and `*.radon` server radons from `dir` under an
    /// explicit policy. Native `.radon` payloads are fail-closed: they
    /// load only when `policy.allow_native_radons` is set *and* the v2
    /// package signature verifies against `policy.trusted_radon_keys`.
    #[must_use]
    pub fn load_dir_with_policy(dir: &Path, policy: &RadonLoadPolicy) -> Self {
        let mut mgr = Self::new();
        let Ok(entries) = fs::read_dir(dir) else {
            return mgr;
        };
        let engine = mgr.wasm_engine();
        for entry in entries.flatten() {
            let path = entry.path();
            match path.extension().and_then(|s| s.to_str()) {
                Some("wasm") => {
                    let bytes = match read_wasm_file_capped(&path) {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            warn!(path = %path.display(), error = %e, "skipping WASM server radon");
                            continue;
                        }
                    };
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("wasm-radon");
                    let config_str = radon_config_for(dir, name);
                    match WasmServerRadon::from_bytes_with_config_and_engine(
                        name,
                        &bytes,
                        config_str,
                        engine.clone(),
                    ) {
                        Ok(radon) => register_loaded_wasm(&mut mgr, name, radon),
                        Err(e) => {
                            warn!(radon = name, error = %e, "failed to load WASM server radon");
                        }
                    }
                }
                Some("radon") => load_radon_package_file(&mut mgr, &path, dir, policy, &engine),
                _ => {}
            }
        }
        mgr
    }

    /// Registers a native or WASM [`ServerRadon`].
    ///
    /// Note: worldgen detection runs in [`Self::load_dir`] where the
    /// concrete `WasmServerRadon` is still available before boxing;
    /// radons registered pre-boxed through this method are hook-only
    /// unless their caller also registers the module with
    /// [`WorldgenGuestRegistry::register_module`].
    pub fn register(&mut self, radon: Arc<dyn ServerRadon>) {
        self.radons.push(radon);
    }

    /// Shared worldgen-guest registry detected during [`Self::load_dir`]
    /// (handed to `WorldState` by `ServerState` construction).
    #[must_use]
    pub fn worldgen_registry(&self) -> Arc<WorldgenGuestRegistry> {
        Arc::clone(&self.worldgen)
    }

    /// Returns the names of all loaded server Radons.
    #[must_use]
    pub fn list(&self) -> Vec<&str> {
        self.radons.iter().map(|r| r.name()).collect()
    }

    /// Dispatches `on_player_join`.
    pub fn dispatch_join(&self, player: &ServerPlayerContext) -> Vec<ServerCommandAction> {
        let mut actions = Vec::new();
        for r in &self.radons {
            r.on_player_join(player, &mut actions);
        }
        actions
    }

    /// Dispatches `on_player_quit`.
    pub fn dispatch_quit(&self, player: &ServerPlayerContext) -> Vec<ServerCommandAction> {
        let mut actions = Vec::new();
        for r in &self.radons {
            r.on_player_quit(player, &mut actions);
        }
        actions
    }

    /// Dispatches `on_player_chat`.
    pub fn dispatch_chat(
        &self,
        player: &ServerPlayerContext,
        msg: &str,
    ) -> (ServerEventResult, Vec<ServerCommandAction>) {
        let mut actions = Vec::new();
        for r in &self.radons {
            if r.on_player_chat(player, msg, &mut actions) == ServerEventResult::Cancel {
                return (ServerEventResult::Cancel, actions);
            }
        }
        (ServerEventResult::Allow, actions)
    }

    /// Dispatches `on_block_break`.
    pub fn dispatch_block_break(
        &self,
        player: &ServerPlayerContext,
        x: i32,
        y: i32,
        z: i32,
        state_id: u16,
    ) -> (ServerEventResult, Vec<ServerCommandAction>) {
        let mut actions = Vec::new();
        for r in &self.radons {
            if r.on_block_break(player, x, y, z, state_id, &mut actions)
                == ServerEventResult::Cancel
            {
                return (ServerEventResult::Cancel, actions);
            }
        }
        (ServerEventResult::Allow, actions)
    }

    /// Dispatches `on_block_place`.
    pub fn dispatch_block_place(
        &self,
        player: &ServerPlayerContext,
        x: i32,
        y: i32,
        z: i32,
        state_id: u16,
    ) -> (ServerEventResult, Vec<ServerCommandAction>) {
        let mut actions = Vec::new();
        for r in &self.radons {
            if r.on_block_place(player, x, y, z, state_id, &mut actions)
                == ServerEventResult::Cancel
            {
                return (ServerEventResult::Cancel, actions);
            }
        }
        (ServerEventResult::Allow, actions)
    }

    /// Dispatches `on_player_damage`.
    pub fn dispatch_damage(
        &self,
        player: &ServerPlayerContext,
        amount: f32,
    ) -> (ServerEventResult, Vec<ServerCommandAction>) {
        let mut actions = Vec::new();
        for r in &self.radons {
            if r.on_player_damage(player, amount, &mut actions) == ServerEventResult::Cancel {
                return (ServerEventResult::Cancel, actions);
            }
        }
        (ServerEventResult::Allow, actions)
    }

    /// Dispatches `on_server_tick`.
    pub fn dispatch_tick(&self, tick: u64) -> Vec<ServerCommandAction> {
        let mut actions = Vec::new();
        for r in &self.radons {
            r.on_server_tick(tick, &mut actions);
        }
        actions
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn _allow_const_check() -> i32 {
        ACTION_ALLOW
    }
}

/// Which hand-built worldgen guest [`worldgen_test_guest_wasm`] builds.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorldgenTestGuest {
    /// Declines non-Overworld dimensions; otherwise fills the floor
    /// section with `minecraft:bedrock` resolved via `rad_resolve_block`
    /// and air above.
    FillFloor,
    /// Like [`WorldgenTestGuest::FillFloor`] but writes state `-1`
    /// (0xFFFF) instead of the resolved bedrock, so the host must
    /// decline the whole chunk as invalid.
    FillInvalid,
    /// `radon_worldgen_chunk` loops forever calling `rad_resolve_block`.
    Trap,
}

/// Hand-built `wasm32` worldgen guest binary for tests (no `wat`
/// feature needed): imports only `radbyte.rad_resolve_block`, exports
/// the three worldgen functions plus memory (4 pages, buffer at 1024),
/// and resolves `"minecraft:bedrock"` via a data segment at offset 0.
#[cfg(test)]
pub(crate) fn worldgen_test_guest_wasm(kind: WorldgenTestGuest) -> Vec<u8> {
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

    fn chunk_body(kind: WorldgenTestGuest) -> Vec<u8> {
        let mut body = Vec::new();
        if kind == WorldgenTestGuest::Trap {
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
        if kind == WorldgenTestGuest::FillInvalid {
            // bedrock = -1 (writes 0xFFFF via i32.store16)
            body.extend_from_slice(&[0x41, 0x7F, 0x21, 8]);
        }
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
    push_section(
        &mut out,
        1,
        &[
            3, 0x60, 2, 0x7F, 0x7F, 1, 0x7F, 0x60, 6, 0x7F, 0x7F, 0x7E, 0x7F, 0x7F, 0x7F, 1, 0x7F,
            0x60, 0, 1, 0x7F,
        ],
    );
    let mut imp = vec![1, 7];
    imp.extend_from_slice(b"radbyte");
    imp.push(17);
    imp.extend_from_slice(b"rad_resolve_block");
    imp.extend_from_slice(&[0x00, 0x00]);
    push_section(&mut out, 2, &imp);
    push_section(&mut out, 3, &[3, 1, 2, 2]);
    push_section(&mut out, 5, &[1, 0, 4]);
    push_section(&mut out, 6, &[1, 0x7F, 0x01, 0x41, 0x00, 0x0B]);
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
    let blocks_body = [0x00, 0x41, 0x80, 0x08, 0x0B]; // i32.const 1024 (sleb)
    let len_body = [0x00, 0x23, 0x00, 0x41, 8, 0x74, 0x0B]; // global.get 0 << 8
    let chunk = chunk_body(kind);
    let mut code = vec![3];
    code.extend_from_slice(&leb128(chunk.len() as u32));
    code.extend_from_slice(&chunk);
    code.extend_from_slice(&leb128(blocks_body.len() as u32));
    code.extend_from_slice(&blocks_body);
    code.extend_from_slice(&leb128(len_body.len() as u32));
    code.extend_from_slice(&len_body);
    push_section(&mut out, 10, &code);
    let mut data = vec![1, 0x00, 0x41, 0x00, 0x0B, 17];
    data.extend_from_slice(b"minecraft:bedrock");
    push_section(&mut out, 11, &data);
    out
}

/// Reads a `.wasm` radon file, rejecting files over [`WASM_MAX_FILE_BYTES`].
/// Reads at most cap + 1 bytes from the opened file (no metadata pre-check,
/// so a file growing or shrinking between check and read cannot slip past
/// the cap: there is no TOCTOU window).
fn read_wasm_file_capped(path: &Path) -> Result<Vec<u8>, String> {
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let mut reader = file.take(WASM_MAX_FILE_BYTES + 1);
    reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > WASM_MAX_FILE_BYTES {
        return Err(format!(
            "wasm radon exceeds {WASM_MAX_FILE_BYTES} byte cap ({} bytes)",
            bytes.len()
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal valid WASM module:
    /// - imports `radbyte.rad_send_chat(i32, i32)`
    /// - exports memory (1 page) with `"hi"` at offset 0
    /// - exports `radon_on_player_join(i32)` -> calls `rad_send_chat(0, 2)`
    /// - exports `radon_on_block_break(i32, i32, i32, i32) -> i32` -> returns `1` (`ACTION_CANCEL`) when `x == 0`
    fn minimal_test_wasm() -> Vec<u8> {
        #[rustfmt::skip]
        let wasm: Vec<u8> = vec![
            0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, // magic + version
            // Type section (id=1): 3 types
            0x01, 0x10, 0x03,
                0x60, 0x02, 0x7F, 0x7F, 0x00,                   // type 0: (i32, i32) -> ()
                0x60, 0x01, 0x7F, 0x00,                         // type 1: (i32) -> ()
                0x60, 0x04, 0x7F, 0x7F, 0x7F, 0x7F, 0x01, 0x7F, // type 2: (i32,i32,i32,i32) -> i32
            // Import section (id=2): radbyte.rad_send_chat : type 0
            0x02, 0x19, 0x01,
                0x07, b'r', b'a', b'd', b'b', b'y', b't', b'e',
                0x0D, b'r', b'a', b'd', b'_', b's', b'e', b'n', b'd', b'_', b'c', b'h', b'a', b't',
                0x00, 0x00,
            // Function section (id=3): func 1 -> type 1, func 2 -> type 2
            0x03, 0x03, 0x02, 0x01, 0x02,
            // Memory section (id=5): 1 page min
            0x05, 0x03, 0x01, 0x00, 0x01,
            // Export section (id=7): memory, radon_on_player_join, radon_on_block_break
            0x07, 0x39, 0x03,
                0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00,
                0x14, b'r', b'a', b'd', b'o', b'n', b'_', b'o', b'n', b'_', b'p', b'l', b'a', b'y', b'e', b'r', b'_', b'j', b'o', b'i', b'n', 0x00, 0x01,
                0x14, b'r', b'a', b'd', b'o', b'n', b'_', b'o', b'n', b'_', b'b', b'l', b'o', b'c', b'k', b'_', b'b', b'r', b'e', b'a', b'k', 0x00, 0x02,
            // Code section (id=10):
            0x0A, 0x15, 0x02,
                // body 1 (radon_on_player_join): i32.const 0; i32.const 2; call 0; end
                0x08, 0x00, 0x41, 0x00, 0x41, 0x02, 0x10, 0x00, 0x0B,
                // body 2 (radon_on_block_break): local.get 0; i32.eqz; end (returns 1 if x==0 else 0)
                0x0A, 0x00, 0x20, 0x00, 0x45, 0x04, 0x7F, 0x41, 0x01, 0x05, 0x41, 0x00, 0x0B, 0x0B,
            // Data section (id=11): offset 0 -> "hi"
            0x0B, 0x08, 0x01, 0x00, 0x41, 0x00, 0x0B, 0x02, b'h', b'i',
        ];
        // Fix section lengths? Let's verify exact lengths:
        // Type section: 1+16? Wait: 0x60,0x02,0x7F,0x7F,0x00 (5) + 0x60,0x01,0x7F,0x00 (4) + 0x60,0x04,0x7F,0x7F,0x7F,0x7F,0x01,0x7F (8) + count(1) = 18 = 0x12!
        // Export section: 1 + (1+6+2=9) + (1+20+2=23) + (1+20+2=23) = 56 = 0x38!
        // Code section: 1 + (1+8=9) + (1+12=13) = 23 = 0x17!
        let _ = wasm;
        // Build with exact helper so byte lengths are always 100% exact!
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut push_sec = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        // 1: Type
        push_sec(
            1,
            &[
                3, 0x60, 2, 0x7F, 0x7F, 0x00, 0x60, 1, 0x7F, 0x00, 0x60, 4, 0x7F, 0x7F, 0x7F, 0x7F,
                1, 0x7F,
            ],
        );
        // 2: Import
        let mut imp = vec![1, 7];
        imp.extend_from_slice(b"radbyte");
        imp.push(13);
        imp.extend_from_slice(b"rad_send_chat");
        imp.extend_from_slice(&[0x00, 0x00]);
        push_sec(2, &imp);
        // 3: Function
        push_sec(3, &[2, 1, 2]);
        // 5: Memory
        push_sec(5, &[1, 0, 1]);
        // 7: Export
        let mut exp = vec![3];
        exp.push(6);
        exp.extend_from_slice(b"memory");
        exp.extend_from_slice(&[0x02, 0x00]);
        exp.push(20);
        exp.extend_from_slice(b"radon_on_player_join");
        exp.extend_from_slice(&[0x00, 0x01]);
        exp.push(20);
        exp.extend_from_slice(b"radon_on_block_break");
        exp.extend_from_slice(&[0x00, 0x02]);
        push_sec(7, &exp);
        // 10: Code
        let b1 = [0x00, 0x41, 0x00, 0x41, 0x02, 0x10, 0x00, 0x0B];
        let b2 = [0x00, 0x20, 0x00, 0x45, 0x0B]; // i32.eqz -> 1 if x == 0 else 0
        let mut code = vec![2, b1.len() as u8];
        code.extend_from_slice(&b1);
        code.push(b2.len() as u8);
        code.extend_from_slice(&b2);
        push_sec(10, &code);
        // 11: Data
        push_sec(11, &[1, 0, 0x41, 0x00, 0x0B, 2, b'h', b'i']);
        out
    }

    #[test]
    fn wasm_server_radon_handles_join_and_block_break() {
        let radon = WasmServerRadon::from_bytes("test-guard", &minimal_test_wasm()).unwrap();
        let mut mgr = ServerRadonManager::new();
        mgr.register(Arc::new(radon));

        let ctx = ServerPlayerContext {
            entity_id: 7,
            username: "Steve".into(),
            x: 0.5,
            y: 64.0,
            z: 0.5,
            hp: 20.0,
        };

        let join_actions = mgr.dispatch_join(&ctx);
        assert_eq!(
            join_actions,
            vec![ServerCommandAction::SendMessage {
                entity_id: 7,
                message: "hi".into()
            }]
        );

        let (res_protected, _) = mgr.dispatch_block_break(&ctx, 0, 63, 0, 9);
        assert_eq!(res_protected, ServerEventResult::Cancel);

        let (res_allowed, _) = mgr.dispatch_block_break(&ctx, 5, 63, 0, 9);
        assert_eq!(res_allowed, ServerEventResult::Allow);
    }

    #[test]
    fn wasm_server_radon_enforces_memory_limits_and_reads_config() {
        // 1. Over-limit memory (300 pages = 19.2 MiB > 16 MiB cap) fails build_store_and_instance
        let mut oom = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        oom.extend_from_slice(&[5, 4, 1, 0, 0xAC, 0x02]); // memory min=300 pages
        let oom_radon = WasmServerRadon::from_bytes("oom-srv", &oom).unwrap();
        assert!(
            oom_radon
                .build_store_and_instance(1, "Steve".into())
                .is_err()
        );

        // 2. Module importing rad_get_config(ptr, max_len) -> i32 and rad_send_chat(ptr, len)
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut push_sec = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        // Types: 0: (i32,i32)->i32, 1: (i32,i32)->(), 2: (i32)->()
        push_sec(
            1,
            &[
                3, 0x60, 2, 0x7F, 0x7F, 1, 0x7F, 0x60, 2, 0x7F, 0x7F, 0x00, 0x60, 1, 0x7F, 0x00,
            ],
        );
        let mut imp = vec![2, 7];
        imp.extend_from_slice(b"radbyte");
        imp.push(14);
        imp.extend_from_slice(b"rad_get_config");
        imp.extend_from_slice(&[0x00, 0x00, 7]);
        imp.extend_from_slice(b"radbyte");
        imp.push(13);
        imp.extend_from_slice(b"rad_send_chat");
        imp.extend_from_slice(&[0x00, 0x01]);
        push_sec(2, &imp);
        push_sec(3, &[1, 2]); // func 2 -> type 2
        push_sec(5, &[1, 0, 1]); // memory min=1
        let mut exp = vec![2, 6];
        exp.extend_from_slice(b"memory");
        exp.extend_from_slice(&[0x02, 0x00, 20]);
        exp.extend_from_slice(b"radon_on_player_join");
        exp.extend_from_slice(&[0x00, 0x02]);
        push_sec(7, &exp);
        // code: call rad_get_config(0, 32) -> n; call rad_send_chat(0, n)
        push_sec(
            10,
            &[1, 13, 0, 0x41, 0, 0x41, 32, 0x10, 0, 0x41, 0, 0x10, 1, 0x0B],
        );

        // Wait: stack order for rad_send_chat(0, n): push 0 FIRST, then call rad_get_config(0, 32)!
        out.clear();
        out.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
        let mut push_sec2 = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        push_sec2(
            1,
            &[
                3, 0x60, 2, 0x7F, 0x7F, 1, 0x7F, 0x60, 2, 0x7F, 0x7F, 0x00, 0x60, 1, 0x7F, 0x00,
            ],
        );
        push_sec2(2, &imp);
        push_sec2(3, &[1, 2]);
        push_sec2(5, &[1, 0, 1]);
        push_sec2(7, &exp);
        // i32.const 0 (ptr); i32.const 0; i32.const 32; call 0 (len); call 1 (rad_send_chat); end
        push_sec2(
            10,
            &[1, 12, 0, 0x41, 0, 0x41, 0, 0x41, 32, 0x10, 0, 0x10, 1, 0x0B],
        );

        let cfg_radon =
            WasmServerRadon::from_bytes_with_config("cfg-srv", &out, "hello=1".into()).unwrap();
        let mut mgr = ServerRadonManager::new();
        mgr.register(Arc::new(cfg_radon));
        let ctx = ServerPlayerContext {
            entity_id: 9,
            username: "Steve".into(),
            x: 0.5,
            y: 64.0,
            z: 0.5,
            hp: 20.0,
        };
        assert_eq!(
            mgr.dispatch_join(&ctx),
            vec![ServerCommandAction::SendMessage {
                entity_id: 9,
                message: "hello=1".into(),
            }]
        );
    }

    fn test_state() -> WasmServerState {
        WasmServerState {
            name: "test".into(),
            entity_id: 7,
            username: "Steve".into(),
            config: String::new(),
            actions: Vec::new(),
            broadcast_count: 0,
            budget_warned: false,
            coords_warned: false,
            capability_warned: false,
            state_warned: false,
            registries: None,
            capabilities: CapabilitySet::parse(""),
            resource_limiter: WasmLimits::server().resource_limiter(),
        }
    }

    #[test]
    fn wasm_server_state_enforces_action_budget() {
        let mut state = test_state();
        for i in 0..(MAX_ACTIONS_PER_HOOK + 36) {
            let accepted = state.push_action(ServerCommandAction::SendMessage {
                entity_id: 7,
                message: format!("m{i}"),
            });
            assert_eq!(accepted, i < MAX_ACTIONS_PER_HOOK, "push {i}");
        }
        assert_eq!(state.actions.len(), MAX_ACTIONS_PER_HOOK);
        assert!(state.budget_warned);
    }

    #[test]
    fn wasm_server_state_caps_broadcasts_below_total_budget() {
        let mut state = test_state();
        for _ in 0..(MAX_BROADCASTS_PER_HOOK + 6) {
            state.push_action(ServerCommandAction::BroadcastChat("hi".into()));
        }
        assert_eq!(state.broadcast_count, MAX_BROADCASTS_PER_HOOK);
        assert_eq!(state.actions.len(), MAX_BROADCASTS_PER_HOOK);
        // The broadcast sub-cap does not block other action types.
        assert!(state.push_action(ServerCommandAction::SendMessage {
            entity_id: 7,
            message: "direct".into(),
        }));
    }

    #[test]
    fn wasm_guest_coordinate_validation() {
        assert!(is_valid_teleport_coords(0.0, 64.0, 0.0));
        assert!(is_valid_teleport_coords(
            MAX_WORLD_XZ,
            MIN_WORLD_Y,
            -MAX_WORLD_XZ
        ));
        assert!(!is_valid_teleport_coords(f64::NAN, 64.0, 0.0));
        assert!(!is_valid_teleport_coords(0.0, f64::INFINITY, 0.0));
        assert!(!is_valid_teleport_coords(0.0, MAX_WORLD_Y_EXCLUSIVE, 0.0));
        assert!(!is_valid_teleport_coords(0.0, MIN_WORLD_Y - 1.0, 0.0));
        assert!(!is_valid_teleport_coords(30_000_000.0, 64.0, 0.0));

        assert!(is_valid_block_coords(0, 319, 0));
        assert!(!is_valid_block_coords(0, 320, 0));
        assert!(!is_valid_block_coords(0, -65, 0));
        assert!(!is_valid_block_coords(30_000_000, 64, 0));
        assert!(!is_valid_block_coords(i32::MIN, 64, 0));
    }

    #[test]
    fn set_block_chunk_loaded_guard() {
        use crate::world::worldgen::DimensionId;
        let loaded: rustc_hash::FxHashSet<(DimensionId, i32, i32)> = [
            (DimensionId::Overworld, 0, 0),
            (DimensionId::Overworld, -1, 2),
        ]
        .into_iter()
        .collect();
        // Inside loaded chunks (incl. negative-coordinate euclid division).
        assert!(radon_set_block_chunk_loaded(&loaded, 0, 0));
        assert!(radon_set_block_chunk_loaded(&loaded, 15, 15));
        assert!(radon_set_block_chunk_loaded(&loaded, -1, 32));
        assert!(radon_set_block_chunk_loaded(&loaded, -16, 47));
        // Chunk (1, 0) and (-1, 0) are not loaded.
        assert!(!radon_set_block_chunk_loaded(&loaded, 16, 0));
        assert!(!radon_set_block_chunk_loaded(&loaded, -1, 0));
        assert!(!radon_set_block_chunk_loaded(
            &rustc_hash::FxHashSet::default(),
            0,
            0
        ));
    }

    #[test]
    fn oversize_wasm_file_rejected_by_loader() {
        let dir = std::env::temp_dir().join(format!("radbyte_wasm_cap_srv_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.wasm");
        let file = fs::File::create(&path).unwrap();
        file.set_len(WASM_MAX_FILE_BYTES + 1).unwrap();
        drop(file);

        assert!(read_wasm_file_capped(&path).is_err());
        assert!(ServerRadonManager::load_dir(&dir).list().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compiled_wasm32_guest_radon_works() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let guest_manifest = root
            .join("examples")
            .join("radon-guest-example")
            .join("Cargo.toml");
        let wasm_path = root
            .join("examples")
            .join("radon-guest-example")
            .join("target")
            .join("wasm32-unknown-unknown")
            .join("release")
            .join("radon_guest_example.wasm");

        if !wasm_path.exists() {
            let status = std::process::Command::new("cargo")
                .args([
                    "build",
                    "--manifest-path",
                    guest_manifest.to_str().unwrap(),
                    "--target",
                    "wasm32-unknown-unknown",
                    "--release",
                ])
                .status()
                .expect("cargo build for wasm32 guest");
            assert!(status.success(), "wasm32 guest build should succeed");
        }

        let wasm_bytes = std::fs::read(&wasm_path).expect("read compiled .wasm");
        let radon = WasmServerRadon::from_bytes_with_config(
            "radon-guest-example",
            &wasm_bytes,
            "protect_x0=true".into(),
        )
        .unwrap();
        let mut mgr = ServerRadonManager::new();
        mgr.register(Arc::new(radon));

        let ctx = ServerPlayerContext {
            entity_id: 7,
            username: "Alice".into(),
            x: 0.5,
            y: 64.0,
            z: 0.5,
            hp: 20.0,
        };
        assert_eq!(
            mgr.dispatch_join(&ctx),
            vec![ServerCommandAction::SendMessage {
                entity_id: 7,
                message: "Welcome Alice [protect_x0=true]".into(),
            }]
        );

        let (res, actions) = mgr.dispatch_block_break(&ctx, 0, 64, 0, 1);
        assert_eq!(res, ServerEventResult::Cancel);
        assert_eq!(
            actions,
            vec![ServerCommandAction::SendMessage {
                entity_id: 7,
                message: "protected by compiled wasm radon".into(),
            }]
        );

        let (res_allowed, actions_allowed) = mgr.dispatch_block_break(&ctx, 5, 64, 0, 1);
        assert_eq!(res_allowed, ServerEventResult::Allow);
        assert!(actions_allowed.is_empty());
    }

    #[test]
    fn capability_set_parsing() {
        // No `capabilities` key: legacy full access (migration default).
        let legacy = CapabilitySet::parse("protect_x0 = true");
        assert!(!legacy.declared);
        assert!(legacy.allows(RadonCapability::Chat));
        assert!(legacy.allows(RadonCapability::Broadcast));
        assert!(legacy.allows(RadonCapability::Teleport));
        assert!(legacy.allows(RadonCapability::WorldWrite));

        // Declared key enforces strictly; `chat` also grants broadcast.
        let chat = CapabilitySet::parse("capabilities = [\"chat\"]");
        assert!(chat.declared);
        assert!(chat.allows(RadonCapability::Chat));
        assert!(chat.allows(RadonCapability::Broadcast));
        assert!(!chat.allows(RadonCapability::Teleport));
        assert!(!chat.allows(RadonCapability::WorldWrite));

        let broadcast = CapabilitySet::parse("capabilities=[\"broadcast\"]");
        assert!(broadcast.allows(RadonCapability::Broadcast));
        assert!(!broadcast.allows(RadonCapability::Chat));

        // Empty declaration grants nothing; unknown names are ignored.
        let empty = CapabilitySet::parse("capabilities = []");
        assert!(empty.declared);
        assert!(!empty.allows(RadonCapability::Chat));
        let mixed = CapabilitySet::parse("capabilities = [\"fly\", \"teleport\"] # note");
        assert!(mixed.allows(RadonCapability::Teleport));
        assert!(!mixed.allows(RadonCapability::WorldWrite));
    }

    /// Module importing `rad_send_chat`, `rad_teleport_player` and
    /// `rad_set_block`; `radon_on_player_join` calls all three
    /// (`send_chat("hi")`, teleport to (0, 64, 0), set block (1, 64, 2) = 5).
    fn capability_actions_wasm() -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut push_sec = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        // Types: 0: (f64,f64,f64)->(), 1: (i32,i32,i32,i32)->(), 2: (i32)->(), 3: (i32,i32)->()
        push_sec(
            1,
            &[
                4, 0x60, 3, 0x7C, 0x7C, 0x7C, 0x00, 0x60, 4, 0x7F, 0x7F, 0x7F, 0x7F, 0x00, 0x60, 1,
                0x7F, 0x00, 0x60, 2, 0x7F, 0x7F, 0x00,
            ],
        );
        let mut imp = vec![3, 7];
        imp.extend_from_slice(b"radbyte");
        imp.push(19);
        imp.extend_from_slice(b"rad_teleport_player");
        imp.extend_from_slice(&[0x00, 0x00, 7]);
        imp.extend_from_slice(b"radbyte");
        imp.push(13);
        imp.extend_from_slice(b"rad_set_block");
        imp.extend_from_slice(&[0x00, 0x01, 7]);
        imp.extend_from_slice(b"radbyte");
        imp.push(13);
        imp.extend_from_slice(b"rad_send_chat");
        imp.extend_from_slice(&[0x00, 0x03]);
        push_sec(2, &imp);
        push_sec(3, &[1, 2]);
        push_sec(5, &[1, 0, 1]);
        let mut exp = vec![2, 6];
        exp.extend_from_slice(b"memory");
        exp.extend_from_slice(&[0x02, 0x00, 20]);
        exp.extend_from_slice(b"radon_on_player_join");
        exp.extend_from_slice(&[0x00, 0x03]);
        push_sec(7, &exp);
        let mut body = vec![0x00]; // locals
        body.extend_from_slice(&[0x41, 0x00, 0x41, 0x02, 0x10, 0x02]); // rad_send_chat(0, 2)
        for v in [0.0_f64, 64.0, 0.0] {
            body.push(0x44); // f64.const
            body.extend_from_slice(&v.to_le_bytes());
        }
        body.extend_from_slice(&[0x10, 0x00]); // rad_teleport_player(...)
        body.extend_from_slice(&[0x41, 1, 0x41, 63, 0x41, 2, 0x41, 5, 0x10, 0x01]); // rad_set_block(...)
        body.push(0x0B);
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        push_sec(10, &code);
        push_sec(11, &[1, 0, 0x41, 0x00, 0x0B, 2, b'h', b'i']);
        out
    }

    #[test]
    fn capabilities_gate_guest_actions() {
        let ctx = ServerPlayerContext {
            entity_id: 7,
            username: "Steve".into(),
            x: 0.5,
            y: 64.0,
            z: 0.5,
            hp: 20.0,
        };
        let send = ServerCommandAction::SendMessage {
            entity_id: 7,
            message: "hi".into(),
        };
        let teleport = ServerCommandAction::TeleportPlayer {
            entity_id: 7,
            x: 0.0,
            y: 64.0,
            z: 0.0,
        };
        let set_block = ServerCommandAction::SetBlock {
            x: 1,
            y: 63,
            z: 2,
            state_id: 5,
        };
        let dispatch = |config: Option<&str>| {
            let radon = match config {
                Some(cfg) => WasmServerRadon::from_bytes_with_config(
                    "caps",
                    &capability_actions_wasm(),
                    cfg.into(),
                )
                .unwrap(),
                None => WasmServerRadon::from_bytes("caps", &capability_actions_wasm()).unwrap(),
            };
            let mut mgr = ServerRadonManager::new();
            mgr.register(Arc::new(radon));
            mgr.dispatch_join(&ctx)
        };

        // No capabilities declared: legacy full access.
        assert_eq!(
            dispatch(None),
            vec![send.clone(), teleport.clone(), set_block.clone()]
        );
        // Strict enforcement once the key is present.
        assert_eq!(dispatch(Some("capabilities = [\"chat\"]")), vec![send]);
        assert_eq!(
            dispatch(Some("capabilities = [\"teleport\"]")),
            vec![teleport]
        );
        assert_eq!(
            dispatch(Some("capabilities = [\"chat\", \"world_write\"]")),
            vec![
                ServerCommandAction::SendMessage {
                    entity_id: 7,
                    message: "hi".into()
                },
                set_block
            ]
        );
        assert!(dispatch(Some("capabilities = []")).is_empty());
    }

    /// Module exporting only `radon_on_block_break(i32, i32, i32, i32) -> i32`
    /// whose body is `unreachable` (always traps).
    fn trapping_block_break_wasm() -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut push_sec = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        push_sec(1, &[1, 0x60, 4, 0x7F, 0x7F, 0x7F, 0x7F, 0x01, 0x7F]);
        push_sec(3, &[1, 0]);
        let mut exp = vec![1, 20];
        exp.extend_from_slice(b"radon_on_block_break");
        exp.extend_from_slice(&[0x00, 0x00]);
        push_sec(7, &exp);
        push_sec(10, &[1, 3, 0x00, 0x00, 0x0B]); // 1 body: locals=0, unreachable, end
        out
    }

    #[test]
    fn fail_closed_config_key_parsing() {
        assert!(config_requests_fail_closed("fail_closed_hooks = true"));
        assert!(config_requests_fail_closed("fail_closed = true\n"));
        assert!(!config_requests_fail_closed("fail_closed_hooks = false"));
        assert!(!config_requests_fail_closed("# fail_closed_hooks = true"));
        assert!(!config_requests_fail_closed(""));
    }

    #[test]
    fn wasm_server_radon_fail_closed_cancels_on_trap_only_when_opted_in() {
        let ctx = ServerPlayerContext {
            entity_id: 7,
            username: "Steve".into(),
            x: 0.5,
            y: 64.0,
            z: 0.5,
            hp: 20.0,
        };

        // Default (fail-open): a trapping hook falls through to Allow.
        let open = WasmServerRadon::from_bytes("trap-open", &trapping_block_break_wasm()).unwrap();
        assert!(!open.fail_closed_hooks);
        let mut mgr = ServerRadonManager::new();
        mgr.register(Arc::new(open));
        let (res, _) = mgr.dispatch_block_break(&ctx, 0, 64, 0, 1);
        assert_eq!(res, ServerEventResult::Allow);

        // Opted in via its radonfig string: the same trap cancels.
        let closed = WasmServerRadon::from_bytes_with_config(
            "trap-closed",
            &trapping_block_break_wasm(),
            "fail_closed_hooks = true".into(),
        )
        .unwrap();
        assert!(closed.fail_closed_hooks);
        let mut mgr = ServerRadonManager::new();
        mgr.register(Arc::new(closed));
        let (res, _) = mgr.dispatch_block_break(&ctx, 0, 64, 0, 1);
        assert_eq!(res, ServerEventResult::Cancel);

        // A hook the guest does not export is not an error: still Allow
        // (this radon has no radon_on_player_chat export).
        let (res, _) = mgr.dispatch_chat(&ctx, "hello");
        assert_eq!(res, ServerEventResult::Allow);
    }

    /// Module importing `rad_set_block(i32,i32,i32,i32)` and exporting
    /// `radon_on_block_break(x, y, z, state_id) -> i32`, which forwards its
    /// arguments to `rad_set_block` and returns `0`. Lets tests drive the
    /// host func with arbitrary (incl. negative / >u16) state IDs and with
    /// a pre-expired store deadline.
    fn set_block_forwarding_wasm() -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut push_sec = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        // Types: 0: (i32,i32,i32,i32)->(), 1: (i32,i32,i32,i32)->i32
        push_sec(
            1,
            &[
                2, 0x60, 4, 0x7F, 0x7F, 0x7F, 0x7F, 0x00, 0x60, 4, 0x7F, 0x7F, 0x7F, 0x7F, 0x01,
                0x7F,
            ],
        );
        let mut imp = vec![1, 7];
        imp.extend_from_slice(b"radbyte");
        imp.push(13);
        imp.extend_from_slice(b"rad_set_block");
        imp.extend_from_slice(&[0x00, 0x00]);
        push_sec(2, &imp);
        push_sec(3, &[1, 1]);
        push_sec(5, &[1, 0, 1]);
        let mut exp = vec![1, 20];
        exp.extend_from_slice(b"radon_on_block_break");
        exp.extend_from_slice(&[0x00, 0x01]);
        push_sec(7, &exp);
        // locals=0; local.get 0; local.get 1; local.get 2; local.get 3;
        // call 0 (rad_set_block); i32.const 0; end
        push_sec(
            10,
            &[
                1, 14, 0, 0x20, 0, 0x20, 1, 0x20, 2, 0x20, 3, 0x10, 0, 0x41, 0, 0x0B,
            ],
        );
        out
    }

    #[test]
    fn epoch_deadline_traps_action_host_func() {
        // Fail-closed mapping of a trapped call -> Cancel (and fail-open ->
        // Allow) is covered by
        // `wasm_server_radon_fail_closed_cancels_on_trap_only_when_opted_in`;
        // here we assert an expired epoch deadline traps the guest instead
        // of silently dropping the action and letting it run to fuel end.
        // (Wasmtime-era adaptation of the wave-6 cooperative-deadline test:
        // expiry is now expressed by setting the store's epoch deadline to
        // 0 ticks beyond the current epoch, instead of a past `Instant`.)
        let radon = WasmServerRadon::from_bytes_with_config(
            "deadline-trap",
            &set_block_forwarding_wasm(),
            "fail_closed_hooks = true".into(),
        )
        .unwrap();

        // Control: fresh deadline queues the action and returns 0.
        let (mut store, instance) = radon.build_store_and_instance(7, "Steve".into()).unwrap();
        let func = instance
            .get_typed_func::<(i32, i32, i32, i32), i32>(&mut store, "radon_on_block_break")
            .unwrap();
        assert_eq!(func.call(&mut store, (1, 64, 2, 5)).unwrap(), 0);
        assert_eq!(
            store.data().actions,
            vec![ServerCommandAction::SetBlock {
                x: 1,
                y: 64,
                z: 2,
                state_id: 5,
            }]
        );

        // Expired epoch deadline: the typed call traps (epoch check fires
        // in guest code before/at the host call), and no action is queued.
        let (mut store, instance) = radon.build_store_and_instance(7, "Steve".into()).unwrap();
        store.set_epoch_deadline(0);
        let func = instance
            .get_typed_func::<(i32, i32, i32, i32), i32>(&mut store, "radon_on_block_break")
            .unwrap();
        assert!(
            func.call(&mut store, (1, 64, 2, 5)).is_err(),
            "expired epoch deadline must trap the guest call"
        );
        assert!(store.data().actions.is_empty());
    }

    #[test]
    fn invalid_state_id_is_dropped_not_coerced_to_air() {
        let provider = Arc::new(crate::registries::synthetic_26_3_test_provider());
        let regs = Arc::new(
            crate::registries::Version26_3Registries::from_provider(provider, true).unwrap(),
        );
        let valid_state = i32::from(regs.blocks.air.min_state);
        // Precondition of the synthetic fixture: u16::MAX is not a state.
        assert!(regs.block_by_state(u16::MAX).is_none());

        let radon = WasmServerRadon::from_bytes("bad-state", &set_block_forwarding_wasm())
            .unwrap()
            .with_registries(regs);
        let (mut store, instance) = radon.build_store_and_instance(7, "Steve".into()).unwrap();
        let func = instance
            .get_typed_func::<(i32, i32, i32, i32), i32>(&mut store, "radon_on_block_break")
            .unwrap();

        // Registry-unknown, negative and >u16 states: dropped (guest keeps
        // running, no trap), warned once, never coerced to state 0 (air).
        for bad in [i32::from(u16::MAX), -1, 70_000] {
            assert_eq!(func.call(&mut store, (1, 64, 2, bad)).unwrap(), 0);
            assert!(
                store.data().actions.is_empty(),
                "state {bad} must not queue an action"
            );
        }
        assert!(store.data().state_warned);

        // A registry-valid state still queues.
        assert_eq!(func.call(&mut store, (1, 64, 2, valid_state)).unwrap(), 0);
        assert_eq!(
            store.data().actions,
            vec![ServerCommandAction::SetBlock {
                x: 1,
                y: 64,
                z: 2,
                state_id: u16::try_from(valid_state).unwrap(),
            }]
        );
    }

    #[test]
    fn worldgen_registry_probes_and_registers_guests() {
        // A module exporting radon_worldgen_chunk (and importing only
        // rad_resolve_block) registers as a worldgen guest.
        let registry = WorldgenGuestRegistry::from_wasm_bytes(
            "wg-fill",
            &worldgen_test_guest_wasm(WorldgenTestGuest::FillFloor),
        )
        .expect("fill guest must register");
        assert_eq!(registry.len(), 1);
        assert!(!registry.is_empty());

        // A plain hook radon (no worldgen export) does not register,
        // and neither does a guest importing hook-only host functions
        // even if it exported the chunk function (probe instantiate
        // fails against the minimal linker).
        assert!(WorldgenGuestRegistry::from_wasm_bytes("wg-hook", &minimal_test_wasm()).is_none());
        assert!(WorldgenGuestRegistry::new().is_empty());
    }

    #[test]
    fn load_dir_detects_worldgen_guests_without_breaking_hooks() {
        let dir = std::env::temp_dir().join(format!(
            "radbyte_server_worldgen_load_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("wg-guest.wasm"),
            worldgen_test_guest_wasm(WorldgenTestGuest::FillFloor),
        )
        .unwrap();
        fs::write(dir.join("hook-only.wasm"), minimal_test_wasm()).unwrap();

        let mgr = ServerRadonManager::load_dir(&dir);
        let mut names = mgr.list();
        names.sort_unstable();
        assert_eq!(names, vec!["hook-only", "wg-guest"]);
        assert_eq!(
            mgr.worldgen_registry().len(),
            1,
            "only the module exporting radon_worldgen_chunk registers as worldgen"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Deterministic test signing key (fixed seed; never a credential).
    const TEST_SIGNER_SEED: [u8; 32] = [7u8; 32];

    fn test_signer_public(seed: [u8; 32]) -> [u8; 32] {
        ed25519_dalek::SigningKey::from_bytes(&seed)
            .verifying_key()
            .to_bytes()
    }

    /// Builds an encoded v2 `.radon` package, signed with `seed` when given.
    fn make_radon_bytes(
        id: &str,
        kind: radon_abi::package::PayloadKind,
        payload: Vec<u8>,
        signer: Option<(&str, [u8; 32])>,
    ) -> Vec<u8> {
        use ed25519_dalek::Signer as _;
        let mut builder = radon_abi::package::RadonPackage::builder(id, "1.0.0")
            .target_nodes(radon_abi::targets::SERVER)
            .capabilities(radon_abi::targets::SERVER)
            .payload_kind(kind)
            .target_os(std::env::consts::OS)
            .target_arch(std::env::consts::ARCH)
            .payload(payload);
        if let Some((signer_id, _)) = signer {
            builder = builder.signer_key_id(signer_id);
        }
        let mut pkg = builder.build().expect("valid test package");
        if let Some((_, seed)) = signer {
            let key = ed25519_dalek::SigningKey::from_bytes(&seed);
            pkg.signature = Some(key.sign(&pkg.signing_payload()).to_bytes());
        }
        pkg.try_encode_v2().expect("test package encodes")
    }

    /// Writes one `.radon` file into a fresh temp dir and loads it under
    /// `policy`, returning the manager (the load dir is cleaned up; the
    /// native shadow copy lives in the private `.radon-shadow` directory
    /// next to it).
    fn load_single_radon(bytes: &[u8], policy: &RadonLoadPolicy) -> ServerRadonManager {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "radbyte_radon_pkg_{}_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("pkg.radon"), bytes).unwrap();
        let mgr = ServerRadonManager::load_dir_with_policy(&dir, policy);
        let _ = fs::remove_dir_all(&dir);
        mgr
    }

    /// Compiles the native test guest with `rustc` (same pattern as the
    /// `rad_core::logic_reload` fixture): a cdylib exporting the native
    /// ABI v1 scalar hooks as `extern "C-unwind"`. Its chat hook catches
    /// its own panic guest-side and returns the panicked sentinel —
    /// on Windows an unwinding panic in a cdylib aborts before it can
    /// reach the host's `catch_unwind` ("cannot catch foreign
    /// exceptions"), which the ABI docs describe.
    fn build_native_fixture_payload(work_dir: &Path) -> Vec<u8> {
        let source = r#"
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
#[repr(C)] struct StrView { ptr: *const u8, len: usize }
impl StrView { fn of(s: &'static str) -> Self { Self { ptr: s.as_ptr(), len: s.len() } } }
#[repr(C)] struct Handle { ptr: *mut c_void }
type SendChat = unsafe extern "C" fn(Handle, StrView, StrView);
type Kick = unsafe extern "C" fn(Handle, StrView, StrView);
type Register = unsafe extern "C" fn(Handle, StrView);
type ReadCfg = unsafe extern "C" fn(Handle, StrView, *mut u8, usize) -> usize;
type Log = unsafe extern "C" fn(Handle, u8, StrView);
#[repr(C)] struct VTable { struct_size: u32, api_version: u32, capabilities: u32, send_chat: Option<SendChat>, kick_player: Option<Kick>, register_command: Option<Register>, read_radonfig: Option<ReadCfg>, log: Option<Log> }
static VTABLE: AtomicUsize = AtomicUsize::new(0);
static HANDLE: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)] pub extern "C-unwind" fn radon_native_init(vt: *const VTable, h: Handle) -> i32 {
    VTABLE.store(vt as usize, Ordering::SeqCst);
    HANDLE.store(h.ptr as usize, Ordering::SeqCst);
    0
}
fn send_chat(msg: &'static str) {
    let vt = unsafe { &*(VTABLE.load(Ordering::SeqCst) as *const VTable) };
    let f = vt.send_chat.expect("host send_chat");
    unsafe { f(Handle { ptr: HANDLE.load(Ordering::SeqCst) as *mut c_void }, StrView::of("Steve"), StrView::of(msg)) };
}
#[unsafe(no_mangle)] pub extern "C-unwind" fn radon_on_player_join(_entity_id: i32) {
    send_chat("native-joined");
}
#[unsafe(no_mangle)] pub extern "C-unwind" fn radon_on_player_chat(entity_id: i32) -> i32 {
    // Guest-side panic isolation (required on Windows/PE cdylibs, where
    // unwinding never reaches the host): catch locally and return the
    // host's panicked sentinel (i32::MIN) so the host drops the hook.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if entity_id == 999 { panic!("native guest panic"); }
        send_chat("native-chat");
        // Concurrency test hook: keep this call in flight long enough for
        // two threads to overlap inside the host hook.
        if entity_id >= 1000 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        0
    })) {
        Ok(code) => code,
        Err(_) => i32::MIN,
    }
}
#[unsafe(no_mangle)] pub extern "C-unwind" fn radon_on_server_tick(tick: i64) {
    if tick == 42 { send_chat("native-tick"); }
}
"#;
        fs::create_dir_all(work_dir).unwrap();
        let src = work_dir.join("native_guest.rs");
        let out = work_dir.join(format!("native_guest.{}", std::env::consts::DLL_EXTENSION));
        fs::write(&src, source).unwrap();
        let status = std::process::Command::new("rustc")
            .args([
                "--edition=2024",
                "--crate-type=cdylib",
                "-C",
                "panic=unwind",
            ])
            .arg(&src)
            .arg("-o")
            .arg(&out)
            .status()
            .expect("rustc for native fixture");
        assert!(status.success(), "native fixture build should succeed");
        fs::read(&out).expect("read native fixture payload")
    }

    #[test]
    fn radon_package_native_policy_matrix_and_panic_isolation() {
        let work_dir = std::env::temp_dir().join(format!(
            "radbyte_native_fixture_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let payload = build_native_fixture_payload(&work_dir);
        let trusted = vec![(
            "test-signer".to_owned(),
            test_signer_public(TEST_SIGNER_SEED),
        )];
        let allow_policy = RadonLoadPolicy::new(true, trusted.clone());
        let native = radon_abi::package::PayloadKind::Native;
        let wasm_kind = radon_abi::package::PayloadKind::Wasm;

        let signed_native = make_radon_bytes(
            "native-test",
            native,
            payload.clone(),
            Some(("test-signer", TEST_SIGNER_SEED)),
        );

        // Signed native + allow_native + trusted key: loads and hooks run.
        let mgr = load_single_radon(&signed_native, &allow_policy);
        assert_eq!(mgr.list(), vec!["native-test"]);
        let ctx = ServerPlayerContext {
            entity_id: 7,
            username: "Steve".into(),
            x: 0.5,
            y: 64.0,
            z: 0.5,
            hp: 20.0,
        };
        assert_eq!(
            mgr.dispatch_join(&ctx),
            vec![ServerCommandAction::SendMessage {
                entity_id: 7,
                message: "native-joined".into()
            }]
        );
        let (res, actions) = mgr.dispatch_chat(&ctx, "hello");
        assert_eq!(res, ServerEventResult::Allow);
        assert_eq!(
            actions,
            vec![ServerCommandAction::SendMessage {
                entity_id: 7,
                message: "native-chat".into()
            }]
        );
        assert_eq!(
            mgr.dispatch_tick(42),
            vec![ServerCommandAction::SendMessage {
                entity_id: 0,
                message: "native-tick".into()
            }]
        );

        // Panic isolation: entity 999 panics in the guest chat hook; the
        // host survives, the hook fails open, and later hooks still work.
        let mut panic_ctx = ctx.clone();
        panic_ctx.entity_id = 999;
        let (res, actions) = mgr.dispatch_chat(&panic_ctx, "boom");
        assert_eq!(res, ServerEventResult::Allow);
        assert!(actions.is_empty());
        let (res, actions) = mgr.dispatch_chat(&ctx, "again");
        assert_eq!(res, ServerEventResult::Allow);
        assert_eq!(actions.len(), 1);
        assert_eq!(mgr.dispatch_join(&ctx).len(), 1);
        drop(mgr);

        // allow_native_radons = false rejects even a validly signed package.
        assert!(
            load_single_radon(&signed_native, &RadonLoadPolicy::default())
                .list()
                .is_empty(),
            "default policy must deny native payloads"
        );
        assert!(
            load_single_radon(
                &signed_native,
                &RadonLoadPolicy::new(false, trusted.clone()),
            )
            .list()
            .is_empty()
        );

        // Unsigned native package: rejected even with the master switch on.
        let unsigned_native = make_radon_bytes("native-test", native, payload.clone(), None);
        assert!(
            load_single_radon(&unsigned_native, &allow_policy)
                .list()
                .is_empty()
        );

        // Wrong signer key (signed by a different key under the trusted id).
        let wrong_key = make_radon_bytes(
            "native-test",
            native,
            payload.clone(),
            Some(("test-signer", [9u8; 32])),
        );
        assert!(
            load_single_radon(&wrong_key, &allow_policy)
                .list()
                .is_empty()
        );

        // Unknown signer id.
        let unknown_signer = make_radon_bytes(
            "native-test",
            native,
            payload.clone(),
            Some(("unknown-signer", TEST_SIGNER_SEED)),
        );
        assert!(
            load_single_radon(&unknown_signer, &allow_policy)
                .list()
                .is_empty()
        );

        // Tampered payload after signing: the signature no longer verifies.
        let mut tampered_pkg = radon_abi::package::RadonPackage::builder("native-test", "1.0.0")
            .target_nodes(radon_abi::targets::SERVER)
            .capabilities(radon_abi::targets::SERVER)
            .payload_kind(native)
            .signer_key_id("test-signer")
            .payload(payload.clone())
            .build()
            .unwrap();
        {
            use ed25519_dalek::Signer as _;
            let key = ed25519_dalek::SigningKey::from_bytes(&TEST_SIGNER_SEED);
            tampered_pkg.signature = Some(key.sign(&tampered_pkg.signing_payload()).to_bytes());
        }
        tampered_pkg.payload[0] ^= 0xFF;
        let tampered = tampered_pkg.try_encode_v2().unwrap();
        assert!(
            load_single_radon(&tampered, &allow_policy)
                .list()
                .is_empty()
        );

        // Signed wasm payload loads under a trusted policy and runs.
        let signed_wasm = make_radon_bytes(
            "wasm-test",
            wasm_kind,
            minimal_test_wasm(),
            Some(("test-signer", TEST_SIGNER_SEED)),
        );
        let mgr = load_single_radon(&signed_wasm, &allow_policy);
        assert_eq!(mgr.list(), vec!["wasm-test"]);
        assert_eq!(
            mgr.dispatch_join(&ctx),
            vec![ServerCommandAction::SendMessage {
                entity_id: 7,
                message: "hi".into()
            }]
        );
        drop(mgr);

        // Unsigned wasm payload keeps the historical allow-with-warn policy
        // even under the default (deny-native) policy.
        let unsigned_wasm = make_radon_bytes("wasm-test", wasm_kind, minimal_test_wasm(), None);
        let mgr = load_single_radon(&unsigned_wasm, &RadonLoadPolicy::default());
        assert_eq!(mgr.list(), vec!["wasm-test"]);

        let _ = fs::remove_dir_all(&work_dir);
    }

    #[test]
    fn native_hook_context_is_thread_local_under_concurrency() {
        let work_dir = std::env::temp_dir().join(format!(
            "radbyte_native_concurrent_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let payload = build_native_fixture_payload(&work_dir);
        let trusted = vec![(
            "test-signer".to_owned(),
            test_signer_public(TEST_SIGNER_SEED),
        )];
        let policy = RadonLoadPolicy::new(true, trusted);
        let bytes = make_radon_bytes(
            "native-concurrent",
            radon_abi::package::PayloadKind::Native,
            payload,
            Some(("test-signer", TEST_SIGNER_SEED)),
        );
        let mgr = Arc::new(load_single_radon(&bytes, &policy));
        assert_eq!(mgr.list(), vec!["native-concurrent"]);

        // Both guest hooks sleep while in flight (entity ids >= 1000), so
        // the two calls below overlap: with shared call state one thread
        // would clear/steal the other's entity id and queued actions.
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = [1000, 1001]
            .into_iter()
            .map(|entity_id| {
                let mgr = Arc::clone(&mgr);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let ctx = ServerPlayerContext {
                        entity_id,
                        username: "Steve".into(),
                        x: 0.5,
                        y: 64.0,
                        z: 0.5,
                        hp: 20.0,
                    };
                    barrier.wait();
                    mgr.dispatch_chat(&ctx, "hello")
                })
            })
            .collect();
        for (offset, handle) in handles.into_iter().enumerate() {
            let (res, actions) = handle.join().expect("hook thread");
            assert_eq!(res, ServerEventResult::Allow);
            assert_eq!(
                actions,
                vec![ServerCommandAction::SendMessage {
                    entity_id: 1000 + offset as i32,
                    message: "native-chat".into(),
                }],
                "thread {offset} must only see its own entity id and actions"
            );
        }

        let _ = fs::remove_dir_all(&work_dir);
    }

    #[test]
    fn native_call_guard_restores_outer_context_and_clears_on_drop() {
        assert!(
            native_state(radon_abi::host::RadonHostHandle {
                ptr: std::ptr::null_mut()
            })
            .is_none()
        );

        let outer = NativeCallGuard::enter(7);
        assert_eq!(with_native_call(|ctx| ctx.entity_id), Some(7));
        let inner = NativeCallGuard::enter(9);
        assert_eq!(with_native_call(|ctx| ctx.entity_id), Some(9));
        drop(inner);
        assert_eq!(with_native_call(|ctx| ctx.entity_id), Some(7));

        let actions = outer.take_actions();
        assert!(actions.is_empty());
        assert_eq!(with_native_call(|ctx| ctx.entity_id), None);
    }

    #[test]
    fn radon_config_for_rejects_unsafe_ids_and_caps_file_size() {
        let base = std::env::temp_dir().join(format!(
            "radbyte_radonfig_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let radons = base.join("radons");
        fs::create_dir_all(&radons).unwrap();
        fs::create_dir_all(base.join("radonfigs")).unwrap();

        // Traversal ids are rejected before any path is joined, even if a
        // matching file exists outside radonfigs/.
        fs::write(base.join("server.toml"), "escaped = true").unwrap();
        assert_eq!(radon_config_for(&radons, "../server"), "");
        assert!(!is_safe_radon_id("../server"));
        assert!(is_safe_radon_id("custom-worldgen"));

        fs::write(base.join("radonfigs").join("safe.toml"), "a = 1\n").unwrap();
        assert_eq!(radon_config_for(&radons, "safe"), "a = 1\n");
        assert_eq!(radon_config_for(&radons, "missing"), "");

        // Files over 64 KiB are ignored, not partially parsed.
        fs::write(
            base.join("radonfigs").join("big.toml"),
            "x".repeat(RADON_CONFIG_MAX_BYTES as usize + 1),
        )
        .unwrap();
        assert_eq!(radon_config_for(&radons, "big"), "");

        let _ = fs::remove_dir_all(&base);
    }
}
