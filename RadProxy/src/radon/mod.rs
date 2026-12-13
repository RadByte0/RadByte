//! Unified **Radon** extension system for `RadProxy`.
//!
//! Radons live in the shared `radons/` directory and can be:
//! - Compiled WebAssembly modules (`*.wasm`) executed in a fuel-metered `wasmtime` sandbox,
//!   with host functions in the `"radbyte"` namespace for reading strings and setting
//!   custom disconnect reasons.
//! - Declarative `*.toml` manifests (e.g. hostname-based backend routing).
//! - Native Rust implementations of [`ProxyRadon`].

use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use radon_abi::v1::API_VERSION;

// `ProxyRadon`/`RadonAction`/`RadonContext` moved here from the former
// `RadAPI` crate (`v1::proxy_types`) in Stage 1b of the RadON
// consolidation: they depend on `rad-core` packet types, so the
// zero-dependency `radon-abi` crate cannot host them. Kept `pub` in this
// module so `crate::radon::{ProxyRadon, RadonAction, RadonContext}`
// usages (proxy/mod.rs, login.rs) are unchanged.

/// Decision returned by a [`ProxyRadon`] hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RadonAction {
    /// Allow processing to continue normally.
    Continue,
    /// Reject/disconnect the client with a formatted reason.
    Deny(TextComponent),
    /// Override the target backend address for this connection.
    RouteTo(SocketAddr),
}

/// Shared read-only context passed to radon hooks.
#[derive(Debug, Clone, Copy)]
pub struct RadonContext {
    /// Client socket address.
    pub peer_addr: SocketAddr,
    /// Current online player count on the proxy.
    pub online_players: i32,
}

/// Trait implemented by all `RadProxy` radons.
pub trait ProxyRadon: Send + Sync {
    /// Unique radon name.
    fn name(&self) -> &str;

    /// Radon version string.
    fn version(&self) -> &str;

    /// Called once when the radon is enabled.
    fn on_enable(&self) {}

    /// Called when a client sends a `Handshake` packet.
    fn on_handshake(&self, _ctx: RadonContext, _handshake: &Handshake) -> RadonAction {
        RadonAction::Continue
    }

    /// Called when a client sends a `LoginStart` packet.
    fn on_login(
        &self,
        _ctx: RadonContext,
        _handshake: &Handshake,
        _login: &LoginStart,
    ) -> RadonAction {
        RadonAction::Continue
    }

    /// Whether this radon can act on `Handshake` packets at all. When no
    /// loaded radon does, the proxy may keep its fast status path.
    fn has_handshake_hook(&self) -> bool {
        true
    }

    /// Whether this radon can act on `LoginStart` packets at all.
    fn has_login_hook(&self) -> bool {
        true
    }

    /// Called once when the radon is disabled on shutdown or reload.
    fn on_disable(&self) {}
}
use rad_core::packet::handshake::Handshake;
use rad_core::packet::login::LoginStart;
use rad_core::prelude::*;
use rad_core::wasm_host::{
    WasmLimits, WasmResourceLimiter, prepare_hook_store, read_guest_str, write_guest_str,
};
use tracing::{info, warn};
use wasmtime::{Caller, Engine, InstancePre, Linker, Module, Store};

/// Shared sandbox limits live in `rad_core::wasm_host` (single source of
/// truth for fuel/memory/wall-clock shared with the server host).
/// Maximum `.wasm` file size accepted by the loader (`32 MiB`). Checked via
/// file metadata before the file is read into memory.
const WASM_MAX_FILE_BYTES: u64 = rad_core::wasm_host::MAX_WASM_FILE_BYTES;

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

/// Built-in declarative host-routing radon loaded from `radons/*.toml` manifests.
struct HostRouteRadon {
    name: String,
    version: String,
    match_host: String,
    target: SocketAddr,
}

impl ProxyRadon for HostRouteRadon {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn on_handshake(&self, _ctx: RadonContext, handshake: &Handshake) -> RadonAction {
        let host = handshake.server_address.split('\0').next().unwrap_or("");
        if host.eq_ignore_ascii_case(&self.match_host) {
            RadonAction::RouteTo(self.target)
        } else {
            RadonAction::Continue
        }
    }
}

/// Per-invocation host state exposed to a `.wasm` radon.
struct WasmHostState {
    ip: String,
    host: String,
    username: String,
    /// Shared (refcounted) radonfig text: never copied per call.
    config: Arc<str>,
    deny_reason: Option<String>,
    /// Wasmtime resource limiter for this hook's store (see
    /// `rad_core::wasm_host`); the wall-clock budget is enforced with an
    /// epoch deadline on the store, not a field here.
    resource_limiter: WasmResourceLimiter,
}

/// Sandboxed WebAssembly radon loaded from `radons/*.wasm`.
///
/// ## Host Functions (`"radbyte"` module)
/// - `rad_get_host(ptr: i32, max_len: i32) -> i32` — writes handshake hostname into WASM memory, returns bytes written.
/// - `rad_get_username(ptr: i32, max_len: i32) -> i32` — writes player username into WASM memory, returns bytes written.
/// - `rad_get_ip(ptr: i32, max_len: i32) -> i32` — writes client IP string into WASM memory, returns bytes written.
/// - `rad_get_config(ptr: i32, max_len: i32) -> i32` — writes `radonfigs/<name>.toml` into WASM memory, returns bytes written.
/// - `rad_set_deny_reason(ptr: i32, len: i32)` — sets custom disconnect reason from WASM memory.
///
/// ## Exported WASM Hooks (all optional)
/// - `radon_on_handshake(protocol: i32, port: i32, next_state: i32) -> i32` (`0` = Continue, `1` = Deny)
/// - `radon_on_login(online_players: i32) -> i32` (`0` = Continue, `1` = Deny)
pub struct WasmRadon {
    name: String,
    /// Shared (refcounted) radonfig text: never copied per call.
    config: Arc<str>,
    /// When `true`, a hook that traps, exhausts fuel, or fails to start
    /// denies the connection instead of falling through to `Continue`.
    /// A hook the guest simply does not export is not an error and still
    /// continues. See [`radon_fail_closed`].
    fail_closed_hooks: bool,
    /// Cheap clone of the [`RadonManager`]'s shared engine.
    engine: Engine,
    /// Module pre-linked against the host-function linker at load time:
    /// per-hook instantiations no longer re-resolve imports.
    instance_pre: InstancePre<WasmHostState>,
    /// Whether the guest exports each hook; absent hooks skip
    /// instantiation entirely (a fresh store/instance is not free).
    has_handshake: bool,
    has_login: bool,
}

impl WasmRadon {
    /// Compiles a `.wasm` module into a sandboxed [`WasmRadon`].
    #[allow(dead_code)]
    pub fn from_bytes(name: impl Into<String>, wasm_bytes: &[u8]) -> Result<Self> {
        Self::from_bytes_with_config(name, wasm_bytes, String::new())
    }

    /// Compiles a `.wasm` module with an associated `radonfigs/<name>.toml` string.
    pub fn from_bytes_with_config(
        name: impl Into<String>,
        wasm_bytes: &[u8],
        config: impl Into<Arc<str>>,
    ) -> Result<Self> {
        let limits = WasmLimits::proxy();
        let engine = limits
            .engine()
            .map_err(|e| Error::InvalidString(format!("invalid wasm radon: {e}")))?;
        Self::from_bytes_with_config_and_engine(name, wasm_bytes, config, engine)
    }

    /// Like [`Self::from_bytes_with_config`] but reuses an existing
    /// [`Engine`] (one shared engine per [`RadonManager`]).
    pub fn from_bytes_with_config_and_engine(
        name: impl Into<String>,
        wasm_bytes: &[u8],
        config: impl Into<Arc<str>>,
        engine: Engine,
    ) -> Result<Self> {
        let module = Module::new(&engine, wasm_bytes)
            .map_err(|e| Error::InvalidString(format!("invalid wasm radon: {e}")))?;
        let linker = Self::build_linker(&engine);
        let instance_pre = linker
            .instantiate_pre(&module)
            .map_err(|e| Error::InvalidString(format!("invalid wasm radon: {e}")))?;
        let config: Arc<str> = config.into();
        let fail_closed_hooks = radon_fail_closed(&config);
        let has_handshake = module.get_export("radon_on_handshake").is_some();
        let has_login = module.get_export("radon_on_login").is_some();

        Ok(Self {
            name: name.into(),
            config,
            fail_closed_hooks,
            engine,
            instance_pre,
            has_handshake,
            has_login,
        })
    }

    fn build_linker(engine: &Engine) -> Linker<WasmHostState> {
        // No per-host wall-clock checks: the store's epoch deadline (set in
        // `call_hook` via `prepare_hook_store`) traps guest code directly,
        // superseding the former cooperative `Instant` checks here.
        let mut linker = Linker::<WasmHostState>::new(engine);

        let _ = linker.func_wrap(
            "radbyte",
            "rad_get_host",
            |mut caller: Caller<'_, WasmHostState>, ptr: i32, max_len: i32| -> i32 {
                let s = caller.data().host.clone();
                write_guest_str(&mut caller, ptr, max_len, &s)
            },
        );
        let _ = linker.func_wrap(
            "radbyte",
            "rad_get_username",
            |mut caller: Caller<'_, WasmHostState>, ptr: i32, max_len: i32| -> i32 {
                let s = caller.data().username.clone();
                write_guest_str(&mut caller, ptr, max_len, &s)
            },
        );
        let _ = linker.func_wrap(
            "radbyte",
            "rad_get_ip",
            |mut caller: Caller<'_, WasmHostState>, ptr: i32, max_len: i32| -> i32 {
                let s = caller.data().ip.clone();
                write_guest_str(&mut caller, ptr, max_len, &s)
            },
        );
        let _ = linker.func_wrap(
            "radbyte",
            "rad_get_config",
            |mut caller: Caller<'_, WasmHostState>, ptr: i32, max_len: i32| -> i32 {
                let s = caller.data().config.clone();
                write_guest_str(&mut caller, ptr, max_len, &s)
            },
        );
        let _ = linker.func_wrap(
            "radbyte",
            "rad_set_deny_reason",
            |mut caller: Caller<'_, WasmHostState>, ptr: i32, len: i32| {
                if let Some(reason) = read_guest_str(&mut caller, ptr, len) {
                    caller.data_mut().deny_reason = Some(reason);
                }
            },
        );

        linker
    }

    /// Runs one hook and returns `(code, deny_reason, errored)`.
    /// `errored` distinguishes "the guest exported this hook but it
    /// trapped / ran out of fuel / failed to start" from "the guest does
    /// not export this hook at all" (`code == None`, `errored == false`),
    /// which is what makes fail-closed denial safe for partial radons.
    fn call_hook(
        &self,
        host_state: WasmHostState,
        fn_name: &str,
        args: &[i32],
    ) -> (Option<i32>, Option<String>, bool) {
        // Fresh store + instance per hook on purpose (no pooling): the
        // compiled Module, Engine and pre-linked InstancePre are cached on
        // `self` (the expensive steps), but guest globals/memory must start
        // pristine for every hook and the guest start section must run per
        // invocation. See `rad_core::wasm_host` module docs for the pooling
        // rationale.
        let mut store = Store::new(&self.engine, host_state);
        store.limiter(|state| &mut state.resource_limiter);
        if prepare_hook_store(&mut store, &WasmLimits::proxy()).is_err() {
            return (None, None, true);
        }
        // Wasmtime instantiation runs the guest `start` section itself
        // (the equivalent of wasmi's former `InstancePre::start`).
        let Ok(instance) = self.instance_pre.instantiate(&mut store) else {
            return (None, None, true);
        };

        let present = instance.get_func(&mut store, fn_name).is_some();
        let code = match args.len() {
            1 => instance
                .get_typed_func::<i32, i32>(&mut store, fn_name)
                .ok()
                .and_then(|f| f.call(&mut store, args[0]).ok()),
            3 => instance
                .get_typed_func::<(i32, i32, i32), i32>(&mut store, fn_name)
                .ok()
                .and_then(|f| f.call(&mut store, (args[0], args[1], args[2])).ok()),
            _ => None,
        };
        let errored = present && code.is_none();

        (code, store.into_data().deny_reason, errored)
    }
}

/// Reads a `.wasm` radon file, rejecting files over [`WASM_MAX_FILE_BYTES`]
/// based on metadata before any bytes are loaded into memory.
fn read_wasm_file_capped(path: &Path) -> Result<Vec<u8>> {
    let len = fs::metadata(path)?.len();
    if len > WASM_MAX_FILE_BYTES {
        return Err(Error::InvalidString(format!(
            "wasm radon exceeds {WASM_MAX_FILE_BYTES} byte cap ({len} bytes)"
        )));
    }
    Ok(fs::read(path)?)
}

impl ProxyRadon for WasmRadon {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        "wasm"
    }

    fn has_handshake_hook(&self) -> bool {
        self.has_handshake
    }

    fn has_login_hook(&self) -> bool {
        self.has_login
    }

    fn on_handshake(&self, ctx: RadonContext, handshake: &Handshake) -> RadonAction {
        if !self.has_handshake {
            return RadonAction::Continue;
        }
        let state = WasmHostState {
            ip: ctx.peer_addr.ip().to_string(),
            host: handshake.server_address.clone(),
            username: String::new(),
            config: self.config.clone(),
            deny_reason: None,
            resource_limiter: WasmLimits::proxy().resource_limiter(),
        };
        let (code, reason, errored) = self.call_hook(
            state,
            "radon_on_handshake",
            &[
                handshake.protocol_version.0,
                i32::from(handshake.server_port),
                handshake.next_state_id(),
            ],
        );
        match code {
            Some(1) => RadonAction::Deny(
                TextComponent::text(
                    reason.unwrap_or_else(|| "Connection rejected by WASM radon.".into()),
                )
                .color("red"),
            ),
            _ if errored && self.fail_closed_hooks => {
                warn!(
                    radon = %self.name,
                    hook = "radon_on_handshake",
                    "wasm radon hook errored; denying connection (fail-closed)"
                );
                RadonAction::Deny(
                    TextComponent::text(
                        reason.unwrap_or_else(|| "Connection rejected: radon hook failed.".into()),
                    )
                    .color("red"),
                )
            }
            _ => RadonAction::Continue,
        }
    }

    fn on_login(
        &self,
        ctx: RadonContext,
        handshake: &Handshake,
        login: &LoginStart,
    ) -> RadonAction {
        if !self.has_login {
            return RadonAction::Continue;
        }
        let state = WasmHostState {
            ip: ctx.peer_addr.ip().to_string(),
            host: handshake.server_address.clone(),
            username: login.username.clone(),
            config: self.config.clone(),
            deny_reason: None,
            resource_limiter: WasmLimits::proxy().resource_limiter(),
        };
        let (code, reason, errored) =
            self.call_hook(state, "radon_on_login", &[ctx.online_players]);
        match code {
            Some(1) => RadonAction::Deny(
                TextComponent::text(
                    reason.unwrap_or_else(|| "Login rejected by WASM radon.".into()),
                )
                .color("red"),
            ),
            _ if errored && self.fail_closed_hooks => {
                warn!(
                    radon = %self.name,
                    hook = "radon_on_login",
                    "wasm radon hook errored; denying login (fail-closed)"
                );
                RadonAction::Deny(
                    TextComponent::text(
                        reason.unwrap_or_else(|| "Login rejected: radon hook failed.".into()),
                    )
                    .color("red"),
                )
            }
            _ => RadonAction::Continue,
        }
    }
}

/// Manages registered [`ProxyRadon`] instances and external radon discovery.
#[derive(Default)]
pub struct RadonManager {
    radons: Vec<Arc<dyn ProxyRadon>>,
    configs: std::collections::HashMap<String, String>,
    /// One shared wasmtime engine for every loaded `.wasm` radon
    /// (created lazily on the first wasm load).
    engine: Option<Engine>,
}

impl RadonManager {
    /// Creates an empty [`RadonManager`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a Rust [`ProxyRadon`] and invokes its `on_enable` hook.
    pub fn register<R: ProxyRadon + 'static>(&mut self, radon: R) {
        let radon = Arc::new(radon);
        info!(
            name = radon.name(),
            version = radon.version(),
            "enabling proxy radon"
        );
        radon.on_enable();
        self.radons.push(radon);
    }

    /// Ensures both `radons_dir` and `radonfigs_dir` exist, loading radons and their configs.
    pub fn load_from_dirs(
        &mut self,
        radons_dir: impl AsRef<Path>,
        radonfigs_dir: impl AsRef<Path>,
    ) -> Result<()> {
        let radons_path = radons_dir.as_ref();
        self.load_radonfigs(radonfigs_dir)?;
        self.load_from_dir(radons_path)
    }

    /// Ensures `radonfigs_dir` exists and loads per-radon `*.toml` config files.
    pub fn load_radonfigs(&mut self, radonfigs_dir: impl AsRef<Path>) -> Result<()> {
        let dir = radonfigs_dir.as_ref();
        if !dir.exists() {
            fs::create_dir_all(dir)?;
            info!(dir = %dir.display(), "created radonfigs directory");
            return Ok(());
        }

        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            match fs::read_to_string(&path) {
                Ok(raw) => {
                    if let Ok(manifest) = toml::from_str::<RadonManifest>(&raw)
                        && manifest.matches_target(RadonTarget::Proxy)
                        && let (Some(host), Some(addr_str)) =
                            (manifest.route_host, manifest.route_to)
                        && let Ok(target) = addr_str.parse::<SocketAddr>()
                    {
                        self.register(HostRouteRadon {
                            name: manifest.id,
                            version: manifest.version,
                            match_host: host,
                            target,
                        });
                    }
                    self.configs.insert(stem.to_owned(), raw);
                }
                Err(err) => {
                    warn!(path = %path.display(), %err, "failed to read radonfig");
                }
            }
        }
        Ok(())
    }

    /// Returns the raw TOML config string for a radon from `radonfigs/<name>.toml`.
    #[allow(dead_code)]
    #[must_use]
    pub fn config_for(&self, name: &str) -> Option<&str> {
        self.configs.get(name).map(String::as_str)
    }

    /// Ensures `radons_dir` exists and loads `*.toml` manifests and `*.wasm` radons.
    pub fn load_from_dir(&mut self, radons_dir: impl AsRef<Path>) -> Result<()> {
        let dir = radons_dir.as_ref();
        if !dir.exists() {
            fs::create_dir_all(dir)?;
            info!(dir = %dir.display(), "created radons directory");
            return Ok(());
        }

        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some("toml") => self.load_toml_manifest(&path),
                Some("wasm") => self.load_wasm_file(&path),
                Some("radon") => self.load_radon_package(&path),
                _ => {}
            }
        }
        Ok(())
    }

    fn load_radon_package(&mut self, path: &Path) {
        let bytes = match read_wasm_file_capped(path) {
            Ok(b) => b,
            Err(err) => {
                warn!(path = %path.display(), %err, "failed to read .radon package");
                return;
            }
        };
        let pkg = match radon_abi::package::RadonPackage::decode(&bytes) {
            Ok(p) => p,
            Err(err) => {
                warn!(path = %path.display(), reason = err, "skipping malformed .radon package");
                return;
            }
        };
        // RadProxy NEVER executes native payloads: `.radon` packages are
        // validated only here, and native kinds are rejected explicitly
        // (they remain excluded even if wasm `.radon` payload execution
        // is added in a later stage).
        if pkg.payload_kind == radon_abi::package::PayloadKind::Native {
            warn!(
                path = %path.display(),
                id = %pkg.id,
                version = %pkg.version,
                "native radon packages are never executed by RadProxy; skipping"
            );
            return;
        }
        if let Err(reason) = pkg.check_compatibility(
            radon_abi::targets::PROXY,
            radon_abi::targets::PROXY,
            std::env::consts::OS,
            std::env::consts::ARCH,
        ) {
            warn!(
                path = %path.display(),
                id = %pkg.id,
                version = %pkg.version,
                reason,
                "skipping incompatible .radon package"
            );
            return;
        }
        info!(
            path = %path.display(),
            id = %pkg.id,
            version = %pkg.version,
            payload_bytes = pkg.payload.len(),
            "validated compatible .radon package"
        );
    }

    fn load_toml_manifest(&mut self, path: &Path) {
        match fs::read_to_string(path).and_then(|s| {
            toml::from_str::<RadonManifest>(&s)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        }) {
            Ok(manifest) => {
                if !manifest.matches_target(RadonTarget::Proxy) {
                    return;
                }
                if manifest.api_version > API_VERSION {
                    warn!(
                        id = %manifest.id,
                        found_api = manifest.api_version,
                        supported_api = API_VERSION,
                        "radon manifest targets a newer host API version"
                    );
                }
                info!(
                    id = %manifest.id,
                    version = %manifest.version,
                    api = manifest.api_version,
                    description = %manifest.description,
                    "discovered proxy radon manifest"
                );
                if let (Some(host), Some(addr_str)) = (manifest.route_host, manifest.route_to) {
                    match addr_str.parse::<SocketAddr>() {
                        Ok(target) => {
                            self.register(HostRouteRadon {
                                name: manifest.id,
                                version: manifest.version,
                                match_host: host,
                                target,
                            });
                        }
                        Err(err) => {
                            warn!(path = %path.display(), %err, "invalid route_to address in radon manifest");
                        }
                    }
                }
            }
            Err(err) => {
                warn!(path = %path.display(), %err, "failed to parse radon manifest");
            }
        }
    }

    fn load_wasm_file(&mut self, path: &Path) {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed-wasm");
        let cfg = self.config_for(name).unwrap_or("").to_owned();
        let engine = match self.engine.clone() {
            Some(engine) => engine,
            None => {
                let engine = match WasmLimits::proxy().engine() {
                    Ok(engine) => engine,
                    Err(err) => {
                        warn!(path = %path.display(), %err, "failed to create wasm engine");
                        return;
                    }
                };
                self.engine = Some(engine.clone());
                engine
            }
        };
        match read_wasm_file_capped(path).and_then(|bytes| {
            WasmRadon::from_bytes_with_config_and_engine(name, &bytes, cfg, engine)
        }) {
            Ok(radon) => {
                info!(path = %path.display(), name, "loaded WASM radon");
                self.register(radon);
            }
            Err(err) => {
                warn!(path = %path.display(), %err, "failed to load WASM radon");
            }
        }
    }

    /// Whether any loaded radon can act on `Handshake` packets. When this
    /// is `false` (e.g. only wasm radons without a handshake export), the
    /// caller may keep the fast status path instead of dispatching.
    #[must_use]
    pub fn has_handshake_hook(&self) -> bool {
        self.radons.iter().any(|r| r.has_handshake_hook())
    }

    /// Whether any loaded radon can act on `LoginStart` packets.
    #[must_use]
    pub fn has_login_hook(&self) -> bool {
        self.radons.iter().any(|r| r.has_login_hook())
    }

    /// Runs `on_handshake` across all registered radons.
    #[must_use]
    pub fn dispatch_handshake(&self, ctx: RadonContext, handshake: &Handshake) -> RadonAction {
        if !self.has_handshake_hook() {
            return RadonAction::Continue;
        }
        let mut route_override = None;
        for radon in &self.radons {
            match radon.on_handshake(ctx, handshake) {
                RadonAction::Continue => {}
                RadonAction::Deny(reason) => return RadonAction::Deny(reason),
                RadonAction::RouteTo(addr) => route_override = Some(addr),
            }
        }
        route_override.map_or(RadonAction::Continue, RadonAction::RouteTo)
    }

    /// Runs `on_login` across all registered radons.
    #[must_use]
    pub fn dispatch_login(
        &self,
        ctx: RadonContext,
        handshake: &Handshake,
        login: &LoginStart,
    ) -> RadonAction {
        if !self.has_login_hook() {
            return RadonAction::Continue;
        }
        let mut route_override = None;
        for radon in &self.radons {
            match radon.on_login(ctx, handshake, login) {
                RadonAction::Continue => {}
                RadonAction::Deny(reason) => return RadonAction::Deny(reason),
                RadonAction::RouteTo(addr) => route_override = Some(addr),
            }
        }
        route_override.map_or(RadonAction::Continue, RadonAction::RouteTo)
    }

    /// Returns `(name, version)` pairs for all loaded radons.
    #[must_use]
    pub fn list(&self) -> Vec<(&str, &str)> {
        self.radons
            .iter()
            .map(|r| (r.name(), r.version()))
            .collect()
    }

    /// Returns the number of loaded radons.
    #[must_use]
    pub fn len(&self) -> usize {
        self.radons.len()
    }

    /// Disables all loaded radons on shutdown.
    pub fn disable_all(&self) {
        for radon in &self.radons {
            radon.on_disable();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BlockMaintenanceRadon;
    impl ProxyRadon for BlockMaintenanceRadon {
        fn name(&self) -> &str {
            "maintenance"
        }
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn on_handshake(&self, _ctx: RadonContext, hs: &Handshake) -> RadonAction {
            if hs.server_address == "blocked.radbyte.xyz" {
                RadonAction::Deny(TextComponent::text("Blocked by radon"))
            } else {
                RadonAction::Continue
            }
        }
    }

    #[test]
    fn radon_can_deny_handshake() {
        let mut manager = RadonManager::new();
        manager.register(BlockMaintenanceRadon);

        let ctx = RadonContext {
            peer_addr: "127.0.0.1:50000".parse().unwrap(),
            online_players: 0,
        };
        let hs = Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "blocked.radbyte.xyz".into(),
            server_port: 25565,
            next_state: ConnectionState::Login,
        };

        assert!(matches!(
            manager.dispatch_handshake(ctx, &hs),
            RadonAction::Deny(_)
        ));
    }

    #[test]
    fn wasm_radon_executes_fuel_metered_hook() {
        // Minimal valid WASM module exporting `radon_on_handshake(i32, i32, i32) -> i32` returning 1 (Deny).
        let wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6D, // magic
            0x01, 0x00, 0x00, 0x00, // version
            0x01, 0x08, 0x01, 0x60, 0x03, 0x7F, 0x7F, 0x7F, 0x01, 0x7F, // type
            0x03, 0x02, 0x01, 0x00, // func
            0x07, 0x16, 0x01, 0x12, b'r', b'a', b'd', b'o', b'n', b'_', b'o', b'n', b'_', b'h',
            b'a', b'n', b'd', b's', b'h', b'a', b'k', b'e', 0x00, 0x00, // export
            0x0A, 0x06, 0x01, 0x04, 0x00, 0x41, 0x01, 0x0B, // code
        ];

        let mut manager = RadonManager::new();
        manager.register(WasmRadon::from_bytes("test-wasm", wasm).unwrap());

        let ctx = RadonContext {
            peer_addr: "127.0.0.1:50000".parse().unwrap(),
            online_players: 0,
        };
        let hs = Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "play.radbyte.xyz".into(),
            server_port: 25565,
            next_state: ConnectionState::Login,
        };

        assert!(matches!(
            manager.dispatch_handshake(ctx, &hs),
            RadonAction::Deny(_)
        ));
    }

    #[test]
    fn wasm_radon_without_hooks_reports_none_and_skips_dispatch() {
        // Empty module: no exports at all.
        let wasm: &[u8] = &[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut manager = RadonManager::new();
        manager.register(WasmRadon::from_bytes("empty-wasm", wasm).unwrap());

        assert!(!manager.has_handshake_hook());
        assert!(!manager.has_login_hook());

        let ctx = RadonContext {
            peer_addr: "127.0.0.1:50000".parse().unwrap(),
            online_players: 0,
        };
        let hs = Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "play.radbyte.xyz".into(),
            server_port: 25565,
            next_state: ConnectionState::Login,
        };
        let login = LoginStart {
            username: "Steve".into(),
            player_uuid: uuid::Uuid::nil(),
        };
        assert_eq!(manager.dispatch_handshake(ctx, &hs), RadonAction::Continue);
        assert_eq!(
            manager.dispatch_login(ctx, &hs, &login),
            RadonAction::Continue
        );
    }

    #[test]
    fn wasm_radon_enforces_memory_limits() {
        // Module declaring 300 pages (19.2 MiB > 16 MiB limit) and returning 1 (Deny)
        let wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6D, // magic
            0x01, 0x00, 0x00, 0x00, // version
            0x01, 0x08, 0x01, 0x60, 0x03, 0x7F, 0x7F, 0x7F, 0x01, 0x7F, // type
            0x03, 0x02, 0x01, 0x00, // func
            0x05, 0x04, 0x01, 0x00, 0xAC, 0x02, // memory: min = 300 (LEB128 0xAC 0x02)
            0x07, 0x16, 0x01, 0x12, b'r', b'a', b'd', b'o', b'n', b'_', b'o', b'n', b'_', b'h',
            b'a', b'n', b'd', b's', b'h', b'a', b'k', b'e', 0x00, 0x00, // export
            0x0A, 0x06, 0x01, 0x04, 0x00, 0x41, 0x01, 0x0B, // code
        ];

        let mut manager = RadonManager::new();
        manager.register(WasmRadon::from_bytes("oom-wasm", wasm).unwrap());

        let ctx = RadonContext {
            peer_addr: "127.0.0.1:50000".parse().unwrap(),
            online_players: 0,
        };
        let hs = Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "play.radbyte.xyz".into(),
            server_port: 25565,
            next_state: ConnectionState::Login,
        };

        // The resource limiter rejects instantiation cleanly -> falls back to Continue
        assert!(matches!(
            manager.dispatch_handshake(ctx, &hs),
            RadonAction::Continue
        ));
    }

    #[test]
    fn oversize_wasm_file_rejected_by_loader() {
        let dir =
            std::env::temp_dir().join(format!("radbyte_wasm_cap_proxy_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.wasm");
        let file = fs::File::create(&path).unwrap();
        file.set_len(WASM_MAX_FILE_BYTES + 1).unwrap();
        drop(file);

        assert!(read_wasm_file_capped(&path).is_err());
        let mut manager = RadonManager::new();
        manager.load_from_dir(&dir).unwrap();
        assert_eq!(manager.len(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compiled_wasm32_guest_radon_works() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        let guest_manifest = root
            .join("examples")
            .join("radon-guest-proxy")
            .join("Cargo.toml");
        let wasm_path = root
            .join("examples")
            .join("radon-guest-proxy")
            .join("target")
            .join("wasm32-unknown-unknown")
            .join("release")
            .join("radon_guest_proxy.wasm");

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
        let mut manager = RadonManager::new();
        manager.register(
            WasmRadon::from_bytes_with_config("radon-guest-example", &wasm_bytes, "deny_proto=999")
                .unwrap(),
        );

        let ctx = RadonContext {
            peer_addr: "127.0.0.1:50000".parse().unwrap(),
            online_players: 0,
        };
        let denied_hs = Handshake {
            protocol_version: VarInt(999),
            server_address: "play.radbyte.xyz".into(),
            server_port: 25565,
            next_state: ConnectionState::Login,
        };
        assert!(matches!(
            manager.dispatch_handshake(ctx, &denied_hs),
            RadonAction::Deny(ref tc) if tc.text == "blocked by compiled wasm radon"
        ));

        let ok_hs = Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "play.radbyte.xyz".into(),
            server_port: 25565,
            next_state: ConnectionState::Login,
        };
        assert_eq!(
            manager.dispatch_handshake(ctx, &ok_hs),
            RadonAction::Continue
        );
    }

    /// Module exporting only `radon_on_handshake(i32, i32, i32) -> i32`
    /// whose body is `unreachable` (always traps).
    fn trapping_handshake_wasm() -> Vec<u8> {
        let mut out = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
        let mut push_sec = |id: u8, body: &[u8]| {
            out.push(id);
            out.push(body.len() as u8);
            out.extend_from_slice(body);
        };
        push_sec(1, &[1, 0x60, 3, 0x7F, 0x7F, 0x7F, 0x01, 0x7F]);
        push_sec(3, &[1, 0]);
        let mut exp = vec![1, 18];
        exp.extend_from_slice(b"radon_on_handshake");
        exp.extend_from_slice(&[0x00, 0x00]);
        push_sec(7, &exp);
        push_sec(10, &[1, 3, 0x00, 0x00, 0x0B]); // 1 body: locals=0, unreachable, end
        out
    }

    #[test]
    fn fail_closed_config_key_parsing() {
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
    fn wasm_radon_fail_closed_denies_on_trap_only_when_opted_in() {
        let ctx = RadonContext {
            peer_addr: "127.0.0.1:50000".parse().unwrap(),
            online_players: 0,
        };
        let hs = Handshake {
            protocol_version: VarInt(PROTOCOL_VERSION),
            server_address: "play.radbyte.xyz".into(),
            server_port: 25565,
            next_state: ConnectionState::Login,
        };

        // Default (fail-open): a trapping hook falls through to Continue.
        let open = WasmRadon::from_bytes("trap-open", &trapping_handshake_wasm()).unwrap();
        assert!(!open.fail_closed_hooks);
        let mut manager = RadonManager::new();
        manager.register(open);
        assert!(matches!(
            manager.dispatch_handshake(ctx, &hs),
            RadonAction::Continue
        ));

        // Opted in via its radonfig string: the same trap denies.
        let closed = WasmRadon::from_bytes_with_config(
            "trap-closed",
            &trapping_handshake_wasm(),
            "fail_closed_hooks = true",
        )
        .unwrap();
        assert!(closed.fail_closed_hooks);
        let mut manager = RadonManager::new();
        manager.register(closed);
        assert!(matches!(
            manager.dispatch_handshake(ctx, &hs),
            RadonAction::Deny(_)
        ));

        // A hook the guest does not export is not an error: still Continue
        // (this radon has no radon_on_login export).
        let login = LoginStart {
            username: "Steve".into(),
            player_uuid: uuid::Uuid::nil(),
        };
        assert!(matches!(
            manager.dispatch_login(ctx, &hs, &login),
            RadonAction::Continue
        ));
    }

    #[test]
    fn native_radon_package_is_never_executed_by_proxy() {
        let dir = std::env::temp_dir().join(format!(
            "radbyte_proxy_native_guard_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // A compatible native `.radon` package: the proxy validates it
        // but must never register/execute its payload.
        let pkg = radon_abi::package::RadonPackage::builder("native-only", "1.0.0")
            .target_nodes(radon_abi::targets::PROXY)
            .capabilities(radon_abi::targets::PROXY)
            .payload_kind(radon_abi::package::PayloadKind::Native)
            .target_os(std::env::consts::OS)
            .target_arch(std::env::consts::ARCH)
            .payload(b"not a real library".to_vec())
            .build()
            .unwrap();
        fs::write(dir.join("native-only.radon"), pkg.try_encode_v2().unwrap()).unwrap();

        let mut manager = RadonManager::new();
        manager.load_from_dir(&dir).unwrap();
        assert_eq!(
            manager.len(),
            0,
            "native .radon must not register on the proxy"
        );
        assert!(manager.list().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
