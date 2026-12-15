//! Loadable Minecraft Java 26.3 (`protocol 777`) server & protocol runtime (`rad_version_26_3`).

#![warn(missing_docs)]

pub mod abi;
pub mod checkpoint;
pub mod config;
pub mod dll_gameplay;
pub mod gameplay;
pub mod net;
pub mod radon;
pub mod registries;
pub mod world;
pub mod world_core;

// Plan 9.8: miMalloc as this cdylib's global allocator (same pattern as
// the RadServer/RadProxy host binaries). FFI-safety audit of `abi.rs`:
// every `#[no_mangle]` export either returns a scalar (`i32`/`u32`), or
// copies into caller-provided storage — `rad_version_info` and
// `rad_logic_get_vtable` write a caller-owned struct, and the string
// getters (`rad_version_item_name`, `rad_version_block_name_by_state`,
// `rad_version_format_status_json`) copy via `write_out_str` into the
// caller's `out_ptr`/`out_cap` buffer. No export returns a Rust-allocated
// buffer (`Box::into_raw`/`CString`/leaked `Vec`): ownership of allocated
// memory never crosses the boundary in either direction (the cdylib only
// borrows host slices and copies into host buffers; `LogicVTable`
// callbacks likewise receive borrowed `ByteView`s and fill caller
// buffers). Allocations therefore stay within the allocator that created
// them, so a non-miMalloc host embedding this cdylib cannot be handed a
// pointer it would free with the wrong allocator. If a future export
// transfers ownership of an allocated buffer, it must ship a matching
// free function (or switch to a caller-buffer/`write_out_str` shape)
// before this allocator assumption can hold.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rad_core::version_package::LoadedVersionPackage;
use tokio::net::TcpListener;
use tracing::{error, info, warn};

use crate::config::{SERVER_CONFIG_VERSION, ServerConfig};
pub use crate::net::tick::{TickHook, TickPhase};
use crate::net::{ServerState, handle_connection_with_login_permit};

async fn shutdown_signal() {
    #[cfg(windows)]
    {
        match tokio::signal::windows::ctrl_close() {
            Ok(mut close) => {
                tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = close.recv() => {} }
            }
            Err(e) => {
                tracing::warn!(error = %e, "unable to register console-close handler");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Bounded limiter for concurrent unfinished connections/logins.
///
/// Each accepted TCP connection must hold a permit only until its login
/// finishes: the permit is passed into
/// [`crate::net::handle_connection_with_login_permit`] and dropped once
/// the play session registers (status pings drop it when the status
/// exchange finishes), not held for the whole play session (plan 7.8).
/// [`LoginLimiter::try_acquire`] never queues: when no permit is
/// available the accept loop rejects the freshly accepted stream
/// immediately, bounding slow-loris-style half-open logins without
/// delaying the accept loop. Permit release is RAII (drop).
#[derive(Clone, Debug)]
pub struct LoginLimiter {
    semaphore: Arc<tokio::sync::Semaphore>,
    limit: usize,
}

impl LoginLimiter {
    /// Creates a limiter admitting at most `limit` concurrent holders.
    /// `limit == 0` is treated as `1` (validated config rejects 0 anyway).
    pub fn new(limit: usize) -> Self {
        let limit = limit.max(1);
        Self {
            semaphore: Arc::new(tokio::sync::Semaphore::new(limit)),
            limit,
        }
    }

    /// Maximum concurrent holders admitted by this limiter.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Permits currently available.
    pub fn available_permits(&self) -> usize {
        self.semaphore.available_permits()
    }

    /// Takes a permit if one is free, without waiting.
    pub fn try_acquire(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.semaphore).try_acquire_owned().ok()
    }
}

/// Runs the Minecraft 26.3 (`protocol 777`) server using `cfg_path` (`rad.properties`)
/// and `versions_dir` (`versions/`). Returns `0` on clean shutdown or non-zero on error.
pub fn run_server(cfg_path: &Path, versions_dir: &Path) -> i32 {
    run_server_with_tick_hook(cfg_path, versions_dir, None)
}

/// Runs the built-in runtime with a synchronous hook at each tick boundary.
pub fn run_server_with_tick_hook(
    cfg_path: &Path,
    versions_dir: &Path,
    hook: Option<TickHook>,
) -> i32 {
    let startup_started = std::time::Instant::now();
    let _ = tracing_subscriber::fmt()
        .with_target(false)
        .with_writer(rad_core::console_ui::make_log_writer)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let cfg = match ServerConfig::load_or_create(cfg_path) {
        Ok(c) => c,
        Err(e) => {
            error!(error = %e, path = %cfg_path.display(), "failed to load config");
            return 1;
        }
    };

    let version_package = match LoadedVersionPackage::load_from_versions_dir(
        versions_dir,
        rad_core::MINECRAFT_VERSION,
    ) {
        Ok(pkg) => {
            let pkg = Arc::new(pkg);
            abi::set_active_package(Arc::clone(&pkg));
            abi::set_runtime_paths(cfg_path, versions_dir);
            pkg
        }
        Err(e) => {
            error!(
                error = %e,
                versions_dir = %versions_dir.display(),
                "failed to load required Minecraft version package before opening port"
            );
            return 1;
        }
    };

    let world_root = Path::new(&cfg.level_name);
    if let Err(error) = crate::world::containers::ContainerStore::try_load_from_dir(world_root) {
        error!(world = %world_root.display(), %error, "refusing startup with invalid container storage");
        return 1;
    }
    match rad_version::check_world_compatibility(world_root, &rad_version::MC_26_3) {
        Ok(
            rad_version::WorldCompatibility::Compatible
            | rad_version::WorldCompatibility::EmptyNewWorld
            | rad_version::WorldCompatibility::ConfirmedLegacyRadByteWorld,
        ) => {}
        Ok(rad_version::WorldCompatibility::UnmarkedInsufficientData { reason })
        | Ok(rad_version::WorldCompatibility::Incompatible { reason })
        | Ok(rad_version::WorldCompatibility::CorruptMetadata { reason }) => {
            error!(world = %world_root.display(), "{reason}");
            return 1;
        }
        Err(e) => {
            error!(error = %e, world = %world_root.display(), "failed to verify world profile");
            return 1;
        }
    }

    for dir in [
        format!("{}/region", cfg.level_name),
        format!("{}/players", cfg.level_name),
        "radons".to_owned(),
        "radonfigs".to_owned(),
    ] {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            error!(error = %e, dir, "failed to create server directory");
            return 1;
        }
    }
    info!(
        config_version = SERVER_CONFIG_VERSION,
        config = %cfg_path.display(),
        level_name = %cfg.level_name,
        version = version_package.game_version(),
        protocol = version_package.protocol_version(),
        version_package = %version_package.package_dir().display(),
        "loaded config and version package inside rad_version_26_3"
    );

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            error!(error = %e, "failed to build tokio runtime");
            return 1;
        }
    };

    rt.block_on(async move {
        let bind_addr = cfg.bind_addr;
        let tcp_fast_open = cfg.tcp_fast_open;
        let metrics_bind_addr = cfg.metrics_bind_addr;
        let forwarding = cfg.forwarding_mode;
        let max_global_outbound_bytes = cfg.max_global_outbound_bytes;
        let max_concurrent_logins = cfg.max_concurrent_logins;
        let tps = cfg.tps;
        let view_distance = cfg.view_distance;
        let simulation_distance = cfg.simulation_distance;
        // Install the process-global outbound budget before any player
        // channel exists. Set-once in `net::outbound`: a second server
        // starting in the same process keeps the first budget (and logs).
        if crate::net::configure_default_global_outbound_budget(max_global_outbound_bytes) {
            info!(
                max_global_outbound_bytes,
                "installed process-global outbound byte budget"
            );
        } else {
            warn!(
                max_global_outbound_bytes,
                "process-global outbound budget already installed; keeping existing budget"
            );
        }
        let login_limiter = LoginLimiter::new(max_concurrent_logins);
        let world_dir = PathBuf::from(&cfg.level_name);
        let state = Arc::new(ServerState::new_with_world_dir_and_package(
            cfg,
            Some(world_dir),
            version_package,
        ));
        {
            // The default 256-chunk cache is smaller than one player's
            // view area at the default distance (625 chunks at vd 12),
            // causing constant evict/regenerate churn. Size it from the
            // configured view distance (streamed area plus headroom),
            // with a 1024 floor.
            let side = (2 * view_distance.max(1) + 1) as usize;
            let cache_chunks = (side * side * 2).max(1024);
            state.world.write().set_max_cached_chunks(cache_chunks);
            info!(cache_chunks, "sized chunk cache from view distance");
        }
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        // Plan 5.5 supervisor (visibility only, no restart): await the
        // inner tick task's JoinHandle in a supervisor task so a tick-loop
        // panic is logged loudly instead of vanishing into a dropped
        // handle at shutdown.
        let inner_tick_handle =
            net::tick::spawn_tick_loop_with_hook(Arc::clone(&state), shutdown_rx, hook);
        let tick_handle = tokio::spawn(async move {
            match inner_tick_handle.await {
                Ok(()) => {}
                Err(err) if err.is_panic() => {
                    error!(error = %err, "FATAL: server tick loop panicked; world simulation has stopped");
                }
                Err(err) => {
                    error!(error = %err, "server tick loop terminated abnormally");
                }
            }
        });
        if let Some(metrics_addr) = metrics_bind_addr {
            spawn_server_metrics_server(metrics_addr, Arc::clone(&state));
        }

        let listener = match bind_server_listener(bind_addr, tcp_fast_open) {
            Ok(l) => l,
            Err(e) => {
                error!(%bind_addr, error = %e, "failed to bind RadServer listener");
                return 1;
            }
        };

        let elapsed = startup_started.elapsed().as_secs_f64();
        info!(
            %bind_addr,
            ?forwarding,
            tps,
            view_distance,
            simulation_distance,
            max_global_outbound_bytes,
            max_concurrent_logins,
            config = %cfg_path.display(),
            "Done ({elapsed:.2}s)! For help, type \"help\""
        );
        println!("Done ({elapsed:.2}s)! For help, type \"help\"");

        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        rad_core::console_ui::spawn_command_reader(move |line| {
            let trimmed = line.trim().to_owned();
            trimmed.is_empty() || cmd_tx.send(trimmed).is_ok()
        });

        let rad_cfg_path = rad_core::auto_update::rad_properties_path_for(cfg_path);
        let stop_file = PathBuf::from(".radserver.stop");
        let _ = std::fs::remove_file(&stop_file);
        let mut signal_poll = tokio::time::interval(std::time::Duration::from_millis(500));
        signal_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut poll_ticks: u64 = 0;
        let mut session_tasks = tokio::task::JoinSet::new();
        let console_shutdown = shutdown_signal();
        tokio::pin!(console_shutdown);

        loop {
            while session_tasks.try_join_next().is_some() {}
            tokio::select! {
                _ = &mut console_shutdown => {
                    info!("shutting down RadServer (console signal), disconnecting players and saving world/playerdata");
                    break;
                }
                _ = signal_poll.tick() => {
                    poll_ticks = poll_ticks.wrapping_add(1);
                    if stop_file.exists() {
                        let _ = std::fs::remove_file(&stop_file);
                        info!("shutting down RadServer (stop signal), disconnecting players and saving world/playerdata");
                        break;
                    }
                    if poll_ticks.is_multiple_of(2)
                        && rad_core::auto_update::has_staged_binary_update()
                    {
                        let online = state.players.read().len();
                        if rad_core::auto_update::should_auto_restart_now(&rad_cfg_path, online) {
                            info!(online_players = online, "auto-update threshold met; saving world and restarting to apply update...");
                            let _ = std::fs::write(".radserver.update", b"1");
                            break;
                        }
                    }
                }
                Some(cmd) = cmd_rx.recv() => {
                    if crate::net::handle_console_command(&state, &cmd).await {
                        info!("shutting down RadServer (console stop), disconnecting players and saving world/playerdata");
                        break;
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, peer_addr)) => {
                            state
                                .total_connections
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            // Fast, explicit rejection past the concurrent-login
                            // cap: no queueing, the accepted stream is dropped
                            // (client sees a disconnect) and the accept loop
                            // never blocks on login progress.
                            let Some(login_permit) = login_limiter.try_acquire() else {
                                warn!(
                                    %peer_addr,
                                    limit = login_limiter.limit(),
                                    available = login_limiter.available_permits(),
                                    "rejecting connection: too many concurrent unfinished logins"
                                );
                                drop(stream);
                                continue;
                            };
                            let st = Arc::clone(&state);
                            session_tasks.spawn(async move {
                                // Held only until login completes (play
                                // registration drops it; RAII release
                                // admits the next login).
                                handle_connection_with_login_permit(
                                    stream,
                                    peer_addr,
                                    st,
                                    Some(login_permit),
                                )
                                .await;
                            });
                        }
                        Err(e) => {
                            error!(error = %e, "accept error");
                        }
                    }
                }
            }
        }

        let _ = shutdown_tx.send(true);
        let _ = tick_handle.await;
        state.disconnect_all("Server shutting down.").await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while session_tasks.join_next().await.is_some() {}
        })
        .await;
        info!("shutdown: calling save_all");
        match state.save_all().await {
            Ok(saved) => info!(saved_chunks = saved, "RadServer save complete"),
            Err(e) => error!(error = %e, "failed to save world on shutdown"),
        }
        info!("shutdown: exiting");
        0
    })
}

fn bind_server_listener(
    bind_addr: std::net::SocketAddr,
    tcp_fast_open: bool,
) -> std::io::Result<TcpListener> {
    let domain = if bind_addr.is_ipv4() {
        socket2::Domain::IPV4
    } else {
        socket2::Domain::IPV6
    };
    let sock = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    sock.set_reuse_address(true)?;
    #[cfg(target_os = "linux")]
    if tcp_fast_open {
        rad_core::enable_tcp_fastopen(std::os::fd::AsFd::as_fd(&sock));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = tcp_fast_open;
    sock.set_nonblocking(true)?;
    sock.bind(&bind_addr.into())?;
    sock.listen(4096)?;
    let std_listener: std::net::TcpListener = sock.into();
    TcpListener::from_std(std_listener)
}

fn spawn_server_metrics_server(bind_addr: std::net::SocketAddr, state: Arc<ServerState>) {
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncWriteExt;

    tokio::spawn(async move {
        let listener = match TcpListener::bind(bind_addr).await {
            Ok(l) => l,
            Err(err) => {
                error!(%bind_addr, %err, "failed to bind RadServer Prometheus metrics endpoint");
                return;
            }
        };
        info!(%bind_addr, "RadServer Prometheus /metrics endpoint listening");
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                let path = match tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    read_metrics_request_path(&mut stream),
                )
                .await
                {
                    Ok(Ok(path)) => path,
                    _ => return,
                };
                // The header block is always consumed (bounded, 5s):
                // replying with unread request bytes queued would close
                // the socket with a RST that can discard the response.
                // When `metrics_token` is configured, /metrics requires
                // `Authorization: Bearer <token>` (constant-time compared;
                // read per request so config reloads rotate it); /health
                // stays unauthenticated (liveness only, no data).
                let presented = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    read_metrics_authorization_token(&mut stream),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .flatten();
                if path == "/metrics"
                    && let Some(expected) = state.config.metrics_token.clone()
                    && !metrics_authorized(presented.as_deref(), &expected)
                {
                    let body = "unauthorized\n";
                    let resp = format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain; charset=utf-8\r\nWWW-Authenticate: Bearer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        stream.write_all(resp.as_bytes()),
                    )
                    .await;
                    return;
                }
                let (status, content_type, body) = match path.as_str() {
                    "/health" => ("200 OK", "text/plain; charset=utf-8", "ok\n".to_owned()),
                    "/metrics" => {
                        let online = state.players.read().len();
                        let total = state.total_connections.load(Ordering::Relaxed);
                        let radons = state.radons.read().list().len();
                        let tps_target = state.config.tps;
                        let ticks = state.tick_count.load(Ordering::Relaxed);
                        let last_tick_us = state.last_tick_us.load(Ordering::Relaxed);
                        let max_tick_us = state.max_tick_us.load(Ordering::Relaxed);
                        let last_tick_ms = last_tick_us as f64 / 1000.0;
                        let max_tick_ms = max_tick_us as f64 / 1000.0;
                        let uptime_secs = state.boot_instant.elapsed().as_secs_f64();
                        let tps_actual = if uptime_secs >= 0.05 && ticks > 0 {
                            (ticks as f64 / uptime_secs).min(f64::from(tps_target))
                        } else {
                            f64::from(tps_target)
                        };
                        let loaded_chunks = state.world.read().cached_chunk_count();
                        let saves_total = state.saves_total.load(Ordering::Relaxed);
                        let save_errors_total = state.save_errors_total.load(Ordering::Relaxed);
                        let last_save_ms = state.last_save_ms.load(Ordering::Relaxed);
                        let body = format!(
                            "# HELP radserver_online_players Current players on RadServer.\n# TYPE radserver_online_players gauge\nradserver_online_players {online}\n# HELP radserver_total_connections Total accepted TCP connections.\n# TYPE radserver_total_connections counter\nradserver_total_connections {total}\n# HELP radserver_radons_loaded Number of loaded server Radons.\n# TYPE radserver_radons_loaded gauge\nradserver_radons_loaded {radons}\n# HELP radserver_tps_target Configured target ticks per second.\n# TYPE radserver_tps_target gauge\nradserver_tps_target {tps_target}\n# HELP radserver_tps_actual Measured ticks per second (capped at target).\n# TYPE radserver_tps_actual gauge\nradserver_tps_actual {tps_actual:.2}\n# HELP radserver_ticks_total Total executed server ticks.\n# TYPE radserver_ticks_total counter\nradserver_ticks_total {ticks}\n# HELP radserver_tick_duration_ms Last server tick duration in milliseconds.\n# TYPE radserver_tick_duration_ms gauge\nradserver_tick_duration_ms {last_tick_ms:.3}\n# HELP radserver_tick_duration_max_ms Maximum observed server tick duration in milliseconds.\n# TYPE radserver_tick_duration_max_ms gauge\nradserver_tick_duration_max_ms {max_tick_ms:.3}\n# HELP radserver_loaded_chunks Number of currently cached chunks across dimensions.\n# TYPE radserver_loaded_chunks gauge\nradserver_loaded_chunks {loaded_chunks}\n# HELP radserver_saves_total Total completed periodic world saves.\n# TYPE radserver_saves_total counter\nradserver_saves_total {saves_total}\n# HELP radserver_save_errors_total Total failed periodic world save attempts.\n# TYPE radserver_save_errors_total counter\nradserver_save_errors_total {save_errors_total}\n# HELP radserver_last_save_duration_ms Duration of the last periodic world save in milliseconds.\n# TYPE radserver_last_save_duration_ms gauge\nradserver_last_save_duration_ms {last_save_ms}\n"
                        );
                        ("200 OK", "text/plain; version=0.0.4; charset=utf-8", body)
                    }
                    _ => (
                        "404 Not Found",
                        "text/plain; charset=utf-8",
                        "not found\n".to_owned(),
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    stream.write_all(resp.as_bytes()),
                )
                .await;
            });
        }
    });
}

/// Constant-time slice equality for secrets (mirrors RadProxy's
/// `proxy::auth::constant_time_eq`; RadCore exposes no shared helper):
/// folds length difference and every byte without early exit.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// Extracts the bearer token from one `Authorization:` header line.
/// Header name and scheme are ASCII case-insensitive.
fn bearer_token_from_header(line: &str) -> Option<&str> {
    let (name, value) = line.split_once(':')?;
    if !name.trim().eq_ignore_ascii_case("authorization") {
        return None;
    }
    let value = value.trim();
    let sep = value.find([' ', '\t'])?;
    let (scheme, token) = value.split_at(sep);
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
}

/// Constant-time bearer check for the `/metrics` endpoint.
fn metrics_authorized(presented: Option<&str>, expected: &str) -> bool {
    presented.is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes()))
}

/// Reads header lines (after the already-consumed request line) until
/// the empty line, returning the first `Authorization: Bearer` token
/// if present. Bounded: 32 lines / 512 bytes per line; EOF or a
/// malformed line returns whatever was found so far (`None` →
/// unauthorized when a token is configured). The whole header block
/// is always drained, even after the token line: replying with unread
/// bytes queued would close the socket with a RST. Reading is
/// byte-at-a-time so nothing past the header block is over-read.
async fn read_metrics_authorization_token(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
) -> std::io::Result<Option<String>> {
    use tokio::io::AsyncReadExt;

    let mut found: Option<String> = None;
    for _ in 0..32 {
        let mut line = Vec::new();
        loop {
            match stream.read_u8().await {
                Ok(byte) => line.push(byte),
                Err(_) => return Ok(found),
            }
            if line.len() > 512 {
                return Ok(found);
            }
            if line.ends_with(b"\r\n") {
                break;
            }
        }
        let Ok(text) = std::str::from_utf8(&line[..line.len().saturating_sub(2)]) else {
            return Ok(found);
        };
        if text.is_empty() {
            return Ok(found);
        }
        if found.is_none()
            && let Some(token) = bearer_token_from_header(text)
        {
            found = Some(token.to_owned());
        }
    }
    Ok(found)
}

/// Reads and validates the HTTP request line byte-at-a-time (so a
/// following header block is never over-read), returning the path.
async fn read_metrics_request_path(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
) -> std::io::Result<String> {
    use tokio::io::AsyncReadExt;

    let mut line = Vec::new();
    loop {
        let byte = stream.read_u8().await?;
        line.push(byte);
        if line.len() > 512 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP request line too long",
            ));
        }
        if line.ends_with(b"\r\n") {
            let request = std::str::from_utf8(&line[..line.len() - 2]).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid HTTP request line")
            })?;
            let mut fields = request.split(' ');
            let method = fields.next();
            let path = fields.next().unwrap_or("");
            let version = fields.next();
            if method != Some("GET")
                || !path.starts_with('/')
                || !matches!(version, Some("HTTP/1.0" | "HTTP/1.1"))
                || fields.next().is_some()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unsupported HTTP request line",
                ));
            }
            return Ok(path.to_owned());
        }
    }
}

#[cfg(test)]
mod metrics_token_tests {
    use super::{bearer_token_from_header, constant_time_eq, metrics_authorized};

    #[test]
    fn bearer_token_parsing_is_ascii_case_insensitive() {
        assert_eq!(
            bearer_token_from_header("Authorization: Bearer s3cret"),
            Some("s3cret")
        );
        assert_eq!(
            bearer_token_from_header("AUTHORIZATION: BEARER s3cret"),
            Some("s3cret")
        );
        assert_eq!(
            bearer_token_from_header("aUtHoRiZaTiOn:  bEaReR   s3cret "),
            Some("s3cret")
        );
        assert_eq!(bearer_token_from_header("Authorization: Basic abc"), None);
        assert_eq!(bearer_token_from_header("X-Other: Bearer s3cret"), None);
        assert_eq!(bearer_token_from_header("Authorization: Bearer "), None);
        assert_eq!(bearer_token_from_header("Authorization: Bearer"), None);
        assert_eq!(bearer_token_from_header("no-colon-here"), None);
    }

    #[test]
    fn metrics_authorized_accepts_only_exact_token() {
        assert!(metrics_authorized(Some("s3cret"), "s3cret"));
        assert!(!metrics_authorized(Some("s3creu"), "s3cret"));
        assert!(!metrics_authorized(Some("s3cret-longer"), "s3cret"));
        assert!(!metrics_authorized(Some(""), "s3cret"));
        assert!(!metrics_authorized(None, "s3cret"));
        assert!(constant_time_eq(b"", b""));
        assert!(!constant_time_eq(b"", b"x"));
        assert!(!constant_time_eq(b"x", b""));
    }

    #[tokio::test]
    async fn reads_authorization_token_from_header_block() {
        use super::read_metrics_authorization_token;

        let mut input: &[u8] = b"Host: x\r\nAuthorization: Bearer tok123\r\n\r\n";
        assert_eq!(
            read_metrics_authorization_token(&mut input)
                .await
                .unwrap()
                .as_deref(),
            Some("tok123")
        );
        let mut no_auth: &[u8] = b"Host: x\r\n\r\n";
        assert_eq!(
            read_metrics_authorization_token(&mut no_auth)
                .await
                .unwrap(),
            None
        );
    }
}

#[cfg(test)]
mod login_limiter_tests {
    use super::LoginLimiter;

    #[test]
    fn login_limiter_admits_only_n_concurrent_holders() {
        let limiter = LoginLimiter::new(2);
        assert_eq!(limiter.limit(), 2);
        assert_eq!(limiter.available_permits(), 2);

        let first = limiter.try_acquire().expect("first holder admitted");
        let _second = limiter.try_acquire().expect("second holder admitted");
        assert_eq!(limiter.available_permits(), 0);
        assert!(
            limiter.try_acquire().is_none(),
            "third concurrent holder must be rejected immediately"
        );

        // RAII release on drop admits exactly one more holder.
        drop(first);
        assert_eq!(limiter.available_permits(), 1);
        let _third = limiter
            .try_acquire()
            .expect("holder admitted after release");
        assert!(limiter.try_acquire().is_none());
    }

    #[test]
    fn login_permit_released_at_login_completion_admits_next_holder() {
        // Plan 7.8: the permit is dropped when login completes (play
        // registration), so a finished login frees its slot even though
        // the connection itself stays open for the play session.
        let limiter = LoginLimiter::new(1);
        let login_permit = limiter.try_acquire().expect("login admitted");
        assert!(limiter.try_acquire().is_none());

        drop(login_permit);
        assert_eq!(limiter.available_permits(), 1);
        let _next = limiter
            .try_acquire()
            .expect("next login admitted after completion release");
    }

    #[test]
    fn login_limiter_clamps_zero_to_one() {
        let limiter = LoginLimiter::new(0);
        assert_eq!(limiter.limit(), 1);
        // Bind (do not use a temporary): the permit must stay held across
        // the second assertion, since dropping it releases the slot.
        let _permit = limiter.try_acquire().expect("single holder admitted");
        assert!(limiter.try_acquire().is_none());
    }
}

#[cfg(test)]
mod abi_tests {
    use super::abi::*;
    use rad_core::version_package::{RAD_VERSION_ABI_VERSION, RAD_VERSION_OK, RadVersionInfo};

    #[test]
    fn c_abi_version_info_and_registry_queries_work() {
        assert_eq!(rad_version_abi_version(), RAD_VERSION_ABI_VERSION);
        assert_eq!(rad_version_protocol_version(), rad_core::PROTOCOL_VERSION);

        let mut info = RadVersionInfo {
            struct_size: 0,
            abi_version: 0,
            protocol_version: 0,
            world_data_version: 0,
            game_version: [0; 32],
            target_os: [0; 32],
            target_arch: [0; 32],
        };
        assert_eq!(unsafe { rad_version_info(&mut info) }, RAD_VERSION_OK);
        assert_eq!(info.protocol_version, 777);
        assert_eq!(info.abi_version, 1);

        let stone = b"minecraft:stone";
        assert_eq!(
            unsafe { rad_version_item_id(stone.as_ptr(), stone.len()) },
            rad_core::version_package::RAD_VERSION_ERR_NOT_FOUND
        );
        assert_eq!(
            unsafe { rad_version_block_default_state(stone.as_ptr(), stone.len()) },
            rad_core::version_package::RAD_VERSION_ERR_NOT_FOUND
        );

        let mut status_buf = [0u8; 512];
        let mut status_len = 0usize;
        let motd = b"RadByte DLL";
        assert_eq!(
            unsafe {
                rad_version_format_status_json(
                    motd.as_ptr(),
                    motd.len(),
                    3,
                    20,
                    status_buf.as_mut_ptr(),
                    status_buf.len(),
                    &mut status_len,
                )
            },
            RAD_VERSION_OK
        );
        let status_str = std::str::from_utf8(&status_buf[..status_len]).unwrap();
        assert!(status_str.contains("\"protocol\":777"));
        assert!(status_str.contains("RadByte DLL"));
    }

    #[tokio::test]
    async fn metrics_http_server_reports_health_metrics_and_404() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = std::env::temp_dir().join(format!("rad_metrics_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::config::ServerConfig::load_or_create(&dir.join("server.toml")).unwrap();
        let provider = Arc::new(crate::registries::synthetic_26_3_test_provider());
        let registries = Arc::new(
            crate::registries::Version26_3Registries::from_provider(provider.clone(), true)
                .unwrap(),
        );
        let pkg = Arc::new(
            rad_core::version_package::LoadedVersionPackage::minimal_synthetic_for_tests(&[]),
        );
        let state = Arc::new(crate::net::ServerState::new_with_world_dir_and_registries(
            cfg,
            Some(dir.clone()),
            pkg,
            registries,
        ));
        state.tick_count.store(20, Ordering::Relaxed);
        state.last_tick_us.store(450, Ordering::Relaxed);
        state.max_tick_us.store(900, Ordering::Relaxed);
        state.saves_total.store(2, Ordering::Relaxed);
        state.save_errors_total.store(1, Ordering::Relaxed);
        state.last_save_ms.store(7, Ordering::Relaxed);

        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        super::spawn_server_metrics_server(addr, Arc::clone(&state));
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        let get = |path: &str| {
            let path = path.to_owned();
            async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
                s.write_all(req.as_bytes()).await.unwrap();
                let mut resp = Vec::new();
                s.read_to_end(&mut resp).await.unwrap();
                String::from_utf8(resp).unwrap()
            }
        };

        let health = get("/health").await;
        assert!(health.starts_with("HTTP/1.1 200 OK"));
        assert!(health.ends_with("ok\n"));

        let metrics = get("/metrics").await;
        assert!(metrics.starts_with("HTTP/1.1 200 OK"));
        for expected in [
            "radserver_tps_target 20",
            "radserver_tps_actual ",
            "radserver_ticks_total 20",
            "radserver_tick_duration_ms 0.450",
            "radserver_tick_duration_max_ms 0.900",
            "radserver_loaded_chunks ",
            "radserver_saves_total 2",
            "radserver_save_errors_total 1",
            "radserver_last_save_duration_ms 7",
        ] {
            assert!(
                metrics.contains(expected),
                "missing '{expected}' in /metrics:\n{metrics}"
            );
        }

        let not_found = get("/nope").await;
        assert!(not_found.starts_with("HTTP/1.1 404 Not Found"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn metrics_http_server_requires_bearer_token_when_configured() {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir =
            std::env::temp_dir().join(format!("rad_metrics_token_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::config::ServerConfig::from_file_struct(crate::config::ServerConfigFile {
            metrics_token: Some("s3cret-token".into()),
            ..Default::default()
        })
        .unwrap();
        let provider = Arc::new(crate::registries::synthetic_26_3_test_provider());
        let registries = Arc::new(
            crate::registries::Version26_3Registries::from_provider(provider.clone(), true)
                .unwrap(),
        );
        let pkg = Arc::new(
            rad_core::version_package::LoadedVersionPackage::minimal_synthetic_for_tests(&[]),
        );
        let state = Arc::new(crate::net::ServerState::new_with_world_dir_and_registries(
            cfg,
            Some(dir.clone()),
            pkg,
            registries,
        ));

        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        super::spawn_server_metrics_server(addr, Arc::clone(&state));
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;

        let get = |path: &str, authorization: Option<&str>| {
            let path = path.to_owned();
            let authorization = authorization.map(str::to_owned);
            async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                let mut req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n");
                if let Some(auth) = authorization {
                    req.push_str(&format!("{auth}\r\n"));
                }
                req.push_str("\r\n");
                s.write_all(req.as_bytes()).await.unwrap();
                let mut resp = Vec::new();
                s.read_to_end(&mut resp).await.unwrap();
                String::from_utf8(resp).unwrap()
            }
        };

        // /health stays open without credentials.
        let health = get("/health", None).await;
        assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");

        // /metrics without/with a wrong token is rejected with a
        // Bearer challenge; the exact token (any header/scheme case) wins.
        let unauthenticated = get("/metrics", None).await;
        assert!(
            unauthenticated.starts_with("HTTP/1.1 401 Unauthorized"),
            "{unauthenticated}"
        );
        assert!(unauthenticated.contains("WWW-Authenticate: Bearer"));

        let wrong = get("/metrics", Some("Authorization: Bearer wrong")).await;
        assert!(wrong.starts_with("HTTP/1.1 401 Unauthorized"), "{wrong}");

        let authorized = get("/metrics", Some("AUTHORIZATION: BEARER s3cret-token")).await;
        assert!(authorized.starts_with("HTTP/1.1 200 OK"), "{authorized}");
        assert!(authorized.contains("radserver_tps_target 20"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
