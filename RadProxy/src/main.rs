//! `RadProxy` — High-performance L7 Minecraft proxy and traffic filter.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod auto_update;
mod config;
mod metrics;
mod net;
mod proxy;
mod radon;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use rad_core::cli::{exit_with_pause, print_startup_banner, resolve_config_path};
use rad_core::console_ui::{ConsoleUi, make_log_writer};
use tokio::net::TcpListener;
use tracing::{error, info};

use crate::config::ProxyConfig;
use crate::proxy::auth::ProxyKeypair;
use crate::proxy::{ProxyState, handle_connection};
use crate::radon::RadonManager;

/// Prints the unified `--help`/`-h` output shared by all RadByte binaries.
fn print_cli_help() {
    println!(
        "RadProxy {}\n\nUsage: RadProxy [OPTIONS]\n\nOptions:\n  --version, -V      Print version and exit\n  --help, -h         Print this help and exit\n  --config <path>    Load configuration from <path> (default: proxy.toml)\n  --check-config     Validate the configuration and exit without starting the proxy\n",
        env!("CARGO_PKG_VERSION")
    );
}

/// Whether `--check-config` was passed on the command line.
fn has_check_config_arg() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|arg| arg.to_string_lossy() == "--check-config")
}

/// Initial accept-error backoff (doubles from here).
const ACCEPT_BACKOFF_START: std::time::Duration = std::time::Duration::from_millis(50);
/// Upper bound for accept-error backoff.
const ACCEPT_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(2);

/// Exponential backoff for a failing accept loop: 50 ms, doubling to a 2 s
/// cap, reset after a successful accept. An fd-exhaustion error loop would
/// otherwise spin a core at full speed.
#[derive(Debug, Default)]
struct AcceptBackoff {
    failures: u32,
}

impl AcceptBackoff {
    /// Records a failure and returns the delay before the next attempt.
    fn on_error(&mut self) -> std::time::Duration {
        self.failures = self.failures.saturating_add(1);
        let factor = 1u32 << (self.failures - 1).min(6);
        ACCEPT_BACKOFF_START
            .saturating_mul(factor)
            .min(ACCEPT_BACKOFF_MAX)
    }

    /// Whether the latest failure should be logged at `error!` instead of
    /// `debug!`: only powers of two, so a persistent failure does not flood.
    fn should_log(&self) -> bool {
        self.failures.is_power_of_two()
    }

    /// Resets the sequence after a successful accept.
    fn on_success(&mut self) {
        self.failures = 0;
    }
}

/// Validates the proxy configuration without binding any listener: loads it
/// through the normal loader (which creates a default file when none exists
/// yet) and reports the result. Returns the process exit code.
fn check_proxy_config() -> i32 {
    let cfg_path = resolve_config_path("proxy.toml");
    let existed_before = cfg_path.exists();
    match ProxyConfig::load_or_create(&cfg_path) {
        Ok(_) => {
            if existed_before {
                println!("RadProxy: config OK ({})", cfg_path.display());
            } else {
                println!(
                    "RadProxy: config OK ({}; no config existed, loader created a default)",
                    cfg_path.display()
                );
            }
            0
        }
        Err(err) => {
            eprintln!("RadProxy: invalid config {}: {err}", cfg_path.display());
            1
        }
    }
}

fn main() {
    let cli = rad_core::app::launcher::parse_launcher_cli_args(std::env::args_os().skip(1));
    if cli.help {
        print_cli_help();
        return;
    }
    if cli.version {
        println!("RadProxy {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if has_check_config_arg() {
        std::process::exit(check_proxy_config());
    }
    #[cfg(unix)]
    #[allow(unused_variables)]
    let adopted_upgrade = {
        let mut args = std::env::args().skip(1);
        let mut fd_opt = None;
        while let Some(arg) = args.next() {
            if arg == "--hot-upgrade-fd"
                && let Some(val) = args.next()
                && let Ok(fd) = val.parse::<std::os::unix::io::RawFd>()
            {
                fd_opt = Some(fd);
                break;
            }
        }
        fd_opt.and_then(|fd| match proxy::upgrade::read_snapshot_memfd(fd) {
            Ok(snap) => {
                tracing::info!(
                    sessions = snap.sessions.len(),
                    listeners = snap.listeners.len(),
                    "adopted active sessions from hot upgrade"
                );
                Some(snap)
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to read hot-upgrade snapshot");
                None
            }
        })
    };
    #[cfg(windows)]
    let adopted_upgrade = {
        let mut args = std::env::args().skip(1);
        let mut pipe_opt = None;
        while let Some(arg) = args.next() {
            if arg == "--hot-upgrade-pipe" {
                pipe_opt = args.next();
                break;
            }
        }
        pipe_opt.and_then(|pipe| match read_bounded_snapshot_file(&pipe) {
            Ok(bytes) => match proxy::upgrade::UpgradeSnapshot::decode(&bytes) {
                Ok(snap) => {
                    tracing::info!(
                        sessions = snap.sessions.len(),
                        listeners = snap.listeners.len(),
                        "adopted active sessions from hot upgrade"
                    );
                    Some(snap)
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to decode hot-upgrade snapshot");
                    None
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, "failed to read hot-upgrade pipe");
                None
            }
        })
    };
    let _console_ui = ConsoleUi::start(
        "RadProxy",
        env!("CARGO_PKG_VERSION"),
        &rad_core::app::launcher::format_console_hint(rad_core::app::launcher::LauncherKind::Proxy),
    );
    tracing_subscriber::fmt()
        .with_target(false)
        .with_writer(make_log_writer)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rad_proxy=info".into()),
        )
        .init();

    print_startup_banner("RadProxy", env!("CARGO_PKG_VERSION"), "");

    for dir in ["radons", "radonfigs"] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            error!(error = %e, dir, "failed to create proxy directory");
            exit_with_pause(1);
        }
    }

    let cfg_path = resolve_config_path("proxy.toml");
    let rad_cfg_path = rad_core::auto_update::rad_properties_path_for(&cfg_path);
    rad_core::auto_update::ensure_rad_and_migrate_legacy(
        &cfg_path,
        &rad_cfg_path,
        &["server-port=", "backend-addr="],
    );
    if let Err(err) = rad_core::setup_ui::ensure_proxy_setup(&cfg_path) {
        error!(%err, "proxy setup cancelled");
        exit_with_pause(1);
    }
    let work_dir = cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    if adopted_upgrade.is_none() {
        // Never block listener readiness on a network update check /
        // download before bind: run it on a background thread (it
        // applies + restarts by itself when an update is staged).
        let rad_cfg_path = rad_cfg_path.clone();
        let work_dir = work_dir.to_path_buf();
        std::thread::spawn(move || {
            auto_update::run_startup_auto_update(&rad_cfg_path, &work_dir);
        });
    }
    let mut config = match ProxyConfig::load_or_create(&cfg_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(%err, path = %cfg_path.display(), "failed to load config");
            exit_with_pause(1);
        }
    };
    if let Some(fav) = adopted_upgrade
        .as_ref()
        .and_then(|s| s.favicon_data_uri.clone())
    {
        config.favicon = Some(Arc::from(fav));
    }
    info!(config_version = config.config_version, config = %cfg_path.display(), "loaded config");

    let mut radons = RadonManager::new();
    if let Err(err) = radons.load_from_dirs(&config.radons_dir, &config.radonfigs_dir) {
        error!(%err, radons_dir = %config.radons_dir, radonfigs_dir = %config.radonfigs_dir, "failed to scan radons/radonfigs directories");
    }

    let keypair = if config.online_mode {
        if let Some(der) = adopted_upgrade
            .as_ref()
            .and_then(|s| s.rsa_pkcs8_der.as_deref())
        {
            match ProxyKeypair::from_pkcs8_der(der) {
                Ok(kp) => {
                    info!("restored 1024-bit RSA keypair from hot-upgrade snapshot");
                    Some(Arc::new(kp))
                }
                Err(err) => {
                    tracing::warn!(%err, "failed to restore RSA keypair from snapshot; regenerating");
                    ProxyKeypair::generate().ok().map(Arc::new)
                }
            }
        } else {
            info!("generating 1024-bit RSA keypair for online-mode");
            match ProxyKeypair::generate() {
                Ok(kp) => Some(Arc::new(kp)),
                Err(err) => {
                    error!(%err, "failed to generate RSA keypair");
                    exit_with_pause(1);
                }
            }
        }
    } else {
        None
    };

    let bind_addr = config.bind_addr;
    let online_mode = config.online_mode;
    let server_count = config.servers.len();
    let metrics_bind_addr = config.metrics_bind_addr;
    let query_enabled = config.query_enabled;
    let query_addr = std::net::SocketAddr::new(bind_addr.ip(), config.query_port);
    let tcp_fast_open = config.tcp_fast_open;
    let radon_count = radons.len();
    let state = Arc::new(ProxyState::new_with_config_path(
        config,
        radons,
        keypair,
        cfg_path.to_string_lossy().into_owned(),
    ));
    let reload_state = Arc::clone(&state);
    auto_update::spawn_background_watcher(
        rad_cfg_path.clone(),
        Some(Box::new(move || {
            if let Err(err) = reload_state.reload_current() {
                error!(%err, "failed to hot-reload updated Radon");
            } else {
                info!("hot-reloaded updated Radon(s)");
            }
        })),
    );

    if query_enabled {
        let query_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("rad-query".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to build query runtime");
                rt.block_on(spawn_query_listener(query_addr, query_state));
            })
            .expect("failed to spawn query thread");
    }

    if let Some(metrics_addr) = metrics_bind_addr {
        let metrics_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("rad-metrics".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to build metrics runtime");
                rt.block_on(async move {
                    metrics::http::spawn_metrics_server(metrics_addr, metrics_state);
                    std::future::pending::<()>().await;
                });
            })
            .expect("failed to spawn metrics thread");
    }

    let is_hot_upgraded =
        std::env::args().any(|a| a == "--hot-upgrade-fd" || a == "--hot-upgrade-pipe");
    let rollback_guard = if is_hot_upgraded {
        std::env::current_exe().ok().map(|exe| {
            let prev = rad_core::hot_upgrade::backup_path_for(&exe);
            let mut passthrough_args = Vec::new();
            let mut args = std::env::args_os().skip(1);
            while let Some(arg) = args.next() {
                if arg == "--hot-upgrade-fd" || arg == "--hot-upgrade-pipe" {
                    let _ = args.next();
                    continue;
                }
                passthrough_args.push(arg);
            }
            let guard = rad_core::hot_upgrade::RollbackGuard::new(prev, passthrough_args);
            let watchdog = guard.clone();
            std::thread::Builder::new()
                .name("radproxy-rollback-watchdog".to_owned())
                .spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    if watchdog.is_armed() {
                        tracing::error!(
                            "hot-upgrade startup timed out before becoming healthy; triggering rollback"
                        );
                        if let Err(err) = watchdog.trigger_rollback_now() {
                            tracing::error!(error = %err, "hot-upgrade rollback failed");
                        }
                    }
                })
                .ok();
            guard
        })
    } else {
        None
    };

    #[cfg(unix)]
    run_thread_per_core(
        bind_addr,
        online_mode,
        tcp_fast_open,
        radon_count,
        server_count,
        state,
        rad_cfg_path,
        adopted_upgrade,
        rollback_guard,
    );

    #[cfg(not(unix))]
    run_multi_thread(
        bind_addr,
        online_mode,
        tcp_fast_open,
        radon_count,
        server_count,
        state,
        rad_cfg_path,
        adopted_upgrade,
        rollback_guard,
    );
}

/// Parses a cgroup v2 `cpu.max` file (`"<quota> <period>"`, quota may be
/// `"max"`) into a CPU count. Returns `None` when unlimited or malformed.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only the Linux quota path uses it (tests cover all platforms)
fn parse_cgroup_v2_cpu_max(text: &str) -> Option<f64> {
    let mut fields = text.split_whitespace();
    let quota = fields.next()?;
    let period: u64 = fields.next()?.parse().ok()?;
    if fields.next().is_some() || period == 0 || quota == "max" {
        return None;
    }
    let quota: u64 = quota.parse().ok()?;
    (quota > 0).then(|| quota as f64 / period as f64)
}

/// Parses cgroup v1 `cpu.cfs_quota_us` / `cpu.cfs_period_us` into a CPU
/// count. `-1` quota (unlimited) or invalid values yield `None`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only the Linux quota path uses it (tests cover all platforms)
fn parse_cgroup_v1_quota(quota_us: i64, period_us: i64) -> Option<f64> {
    if quota_us <= 0 || period_us <= 0 {
        return None;
    }
    Some(quota_us as f64 / period_us as f64)
}

/// CPU quota imposed by the container's cgroup, if any (Linux only).
/// cgroup v2 (`/sys/fs/cgroup/cpu.max`) is preferred over v1.
#[cfg(target_os = "linux")]
fn cgroup_cpu_quota() -> Option<f64> {
    if let Ok(text) = std::fs::read_to_string("/sys/fs/cgroup/cpu.max") {
        return parse_cgroup_v2_cpu_max(&text);
    }
    let quota = std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_quota_us").ok()?;
    let period = std::fs::read_to_string("/sys/fs/cgroup/cpu/cpu.cfs_period_us").ok()?;
    parse_cgroup_v1_quota(quota.trim().parse().ok()?, period.trim().parse().ok()?)
}

/// Number of `rad-worker` threads to run: an explicit config override wins;
/// otherwise the CPU quota visible to the process (cgroup) caps
/// `available_parallelism`, with a floor of 2 workers and a fallback to the
/// OS-reported parallelism when no quota is detectable. This keeps memory
/// (one runtime + buffers per worker) proportional to the CPU a container is
/// actually allowed to use rather than to the host's core count.
#[cfg_attr(not(unix), allow(dead_code))]
fn effective_worker_count(
    available: usize,
    quota: Option<f64>,
    override_count: Option<usize>,
) -> usize {
    if let Some(n) = override_count {
        return n.clamp(1, 1024);
    }
    let available = available.max(1);
    match quota {
        Some(q) if q > 0.0 => {
            let by_quota = (q.ceil() as usize).max(1);
            by_quota.clamp(2, available.max(2))
        }
        _ => available,
    }
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn run_thread_per_core(
    bind_addr: std::net::SocketAddr,
    online_mode: bool,
    tcp_fast_open: bool,
    radon_count: usize,
    server_count: usize,
    state: Arc<ProxyState>,
    rad_cfg_path: std::path::PathBuf,
    mut adopted_upgrade: Option<proxy::upgrade::UpgradeSnapshot>,
    rollback_guard: Option<rad_core::hot_upgrade::RollbackGuard>,
) {
    let available = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .max(1);
    // Cap workers to the container's real CPU quota so a 1-core Pterodactyl
    // container does not spawn one runtime per *host* core.
    #[cfg(target_os = "linux")]
    let quota = cgroup_cpu_quota();
    #[cfg(not(target_os = "linux"))]
    let quota = None;
    let workers = effective_worker_count(available, quota, state.current_config().worker_threads);

    let startup_started = std::time::Instant::now();
    let elapsed = startup_started.elapsed().as_secs_f64();
    let ready_line = rad_core::app::launcher::format_ready_line(elapsed);
    info!(
        %bind_addr,
        workers,
        mode = "thread-per-core",
        online_mode,
        radons = radon_count,
        servers = server_count,
        "{ready_line}"
    );
    println!("{ready_line}");

    let adopted_sessions = adopted_upgrade
        .as_mut()
        .map(|s| std::mem::take(&mut s.sessions))
        .unwrap_or_default();
    let mut adopted_listeners: Vec<Option<i64>> = adopted_upgrade
        .as_ref()
        .map(|s| s.listeners.iter().map(|l| Some(l.raw_fd)).collect())
        .unwrap_or_default();
    let adopted_listener_count = adopted_listeners.len();
    let adopted_session_count = adopted_sessions.len();
    // Pin each adopted session to exactly one worker LocalSet: round-robin
    // shares are spawned with `spawn_local` inside that worker, never
    // migrated across threads.
    let mut adopted_session_shares: Vec<Vec<proxy::upgrade::SessionSnapshot>> =
        (0..workers).map(|_| Vec::new()).collect();
    for (idx, sess) in adopted_sessions.into_iter().enumerate() {
        adopted_session_shares[idx % workers].push(sess);
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    // Global connection cap across all workers (per-IP limits alone do
    // not bound total task/buffer memory under a distributed flood).
    let conn_semaphore = Arc::new(tokio::sync::Semaphore::new(8192));
    for idx in 0..workers {
        let state = Arc::clone(&state);
        let conn_semaphore = Arc::clone(&conn_semaphore);
        let mut worker_shutdown = shutdown_rx.clone();
        let adopted_fd = adopted_listeners.get_mut(idx).and_then(Option::take);
        let adopted_sessions = adopted_session_shares
            .get_mut(idx)
            .map(std::mem::take)
            .unwrap_or_default();
        std::thread::Builder::new()
            .name(format!("rad-worker-{idx}"))
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to build worker runtime");
                let local = tokio::task::LocalSet::new();
                rt.block_on(local.run_until(async move {
                    let adopted_listener = adopted_fd.and_then(|fd| {
                        use std::os::unix::io::{FromRawFd, RawFd};
                        let std_l = unsafe { std::net::TcpListener::from_raw_fd(fd as RawFd) };
                        let _ = std_l.set_nonblocking(true);
                        tokio::net::TcpListener::from_std(std_l).ok()
                    });
                    let listener = Arc::new(match adopted_listener {
                        Some(l) => l,
                        None => match bind_reuseport_listener(bind_addr, tcp_fast_open) {
                            Ok(l) => l,
                            Err(err) => {
                                error!(%bind_addr, worker = idx, %err, "failed to bind TCP listener");
                                exit_with_pause(1);
                            }
                        },
                    });
                    state.register_upgrade_listener(Arc::clone(&listener));
                    for sess in adopted_sessions {
                        let sess_state = Arc::clone(&state);
                        tokio::task::spawn_local(async move {
                            proxy::resume_adopted_session(sess, sess_state).await;
                        });
                    }
                    let mut accept_backoff = AcceptBackoff::default();
                    loop {
                        tokio::select! {
                            _ = worker_shutdown.changed() => break,
                            accepted = listener.accept() => {
                                match accepted {
                                    Ok((stream, peer_addr)) => {
                                        accept_backoff.on_success();
                                        match Arc::clone(&conn_semaphore).try_acquire_owned() {
                                            Ok(permit) => {
                                                let state = Arc::clone(&state);
                                                tokio::task::spawn_local(async move {
                                                    let _permit = permit;
                                                    handle_connection(stream, peer_addr, state).await;
                                                });
                                            }
                                            Err(_) => {
                                                tracing::debug!(%peer_addr, "global connection cap reached; dropping connection");
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        let delay = accept_backoff.on_error();
                                        if accept_backoff.should_log() {
                                            error!(worker = idx, %err, delay_ms = delay.as_millis() as u64, "failed to accept connection; backing off");
                                        } else {
                                            tracing::debug!(worker = idx, %err, delay_ms = delay.as_millis() as u64, "failed to accept connection; backing off");
                                        }
                                        tokio::time::sleep(delay).await;
                                    }
                                }
                            }
                        }
                    }
                }));
            })
            .expect("failed to spawn worker thread");
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build control runtime");
    rt.block_on(async move {
        if adopted_session_count > 0 || adopted_listener_count > 0 {
            info!(
                sessions = adopted_session_count,
                listeners = adopted_listener_count,
                elapsed_ms = startup_started.elapsed().as_millis() as u64,
                "Adopted {adopted_session_count} active sessions and {adopted_listener_count} listeners from hot upgrade"
            );
        }
        if let Some(guard) = rollback_guard {
            guard.mark_healthy();
        }
        run_control_loop(state, shutdown_tx, None, rad_cfg_path).await;
    });
}

#[cfg(not(unix))]
#[allow(clippy::too_many_arguments)]
fn run_multi_thread(
    bind_addr: std::net::SocketAddr,
    online_mode: bool,
    _tcp_fast_open: bool,
    radon_count: usize,
    server_count: usize,
    state: Arc<ProxyState>,
    rad_cfg_path: std::path::PathBuf,
    adopted_upgrade: Option<proxy::upgrade::UpgradeSnapshot>,
    rollback_guard: Option<rad_core::hot_upgrade::RollbackGuard>,
) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    rt.block_on(async move {
        let adopted_listener = adopted_upgrade
            .as_ref()
            .and_then(|snap| snap.listeners.first())
            .and_then(|ls| {
                #[cfg(windows)]
                {
                    use std::os::windows::io::FromRawSocket;
                    proxy::upgrade::adopt_wsa_socket(&ls.wsa_protocol_info)
                        .ok()
                        .and_then(|raw| {
                            let std_l = unsafe { std::net::TcpListener::from_raw_socket(raw) };
                            let _ = std_l.set_nonblocking(true);
                            tokio::net::TcpListener::from_std(std_l).ok()
                        })
                }
                #[cfg(not(windows))]
                {
                    let _ = ls;
                    None
                }
            });
        let listener = Arc::new(match adopted_listener {
            Some(l) => l,
            None => match bind_single_listener(bind_addr) {
                Ok(l) => l,
                Err(err) => {
                    error!(%bind_addr, %err, "failed to bind TCP listener");
                    exit_with_pause(1);
                }
            },
        });
        state.register_upgrade_listener(Arc::clone(&listener));
        if let Some(snap) = adopted_upgrade {
            let sess_count = snap.sessions.len();
            let listener_count = snap.listeners.len();
            for sess in snap.sessions {
                let sess_state = Arc::clone(&state);
                tokio::spawn(async move {
                    proxy::resume_adopted_session(sess, sess_state).await;
                });
            }
            info!(
                sessions = sess_count,
                listeners = listener_count,
                "Adopted {sess_count} active sessions and {listener_count} listeners from hot upgrade"
            );
        }

        let elapsed = std::time::Instant::now()
            .duration_since(std::time::Instant::now())
            .as_secs_f64();
        let ready_line = rad_core::app::launcher::format_ready_line(elapsed);
        info!(
            %bind_addr,
            mode = "multi-thread",
            online_mode,
            radons = radon_count,
            servers = server_count,
            "{ready_line}"
        );
        println!("{ready_line}");

        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let accept_state = Arc::clone(&state);
        let conn_semaphore = Arc::new(tokio::sync::Semaphore::new(8192));
        let accept_handle = tokio::spawn(async move {
            let mut accept_backoff = AcceptBackoff::default();
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, peer_addr)) => {
                                accept_backoff.on_success();
                                match Arc::clone(&conn_semaphore).try_acquire_owned() {
                                    Ok(permit) => {
                                        let state = Arc::clone(&accept_state);
                                        tokio::spawn(async move {
                                            let _permit = permit;
                                            handle_connection(stream, peer_addr, state).await;
                                        });
                                    }
                                    Err(_) => {
                                        tracing::debug!(%peer_addr, "global connection cap reached; dropping connection");
                                    }
                                }
                            }
                            Err(err) => {
                                let delay = accept_backoff.on_error();
                                if accept_backoff.should_log() {
                                    error!(%err, delay_ms = delay.as_millis() as u64, "failed to accept connection; backing off");
                                } else {
                                    tracing::debug!(%err, delay_ms = delay.as_millis() as u64, "failed to accept connection; backing off");
                                }
                                tokio::time::sleep(delay).await;
                            }
                        }
                    }
                }
            }
        });

        if let Some(guard) = rollback_guard {
            guard.mark_healthy();
        }

        run_control_loop(state, shutdown_tx, Some(accept_handle), rad_cfg_path).await;
    });
}

/// Bounded read of a Windows hot-upgrade pipe snapshot file.
#[cfg(windows)]
fn read_bounded_snapshot_file(pipe: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(pipe)?;
    let mut bytes = Vec::new();
    file.take((proxy::upgrade::MAX_SNAPSHOT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Verifies a pre-staged launcher update (`<current_exe>.new`) against
/// its release `.sha256` sidecar, using the tag recorded at staging
/// time. Missing/unparsable sidecar fails closed (plan 1.4);
/// mismatch deletes the staged file and fails closed.
fn verify_pre_staged_update() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut staged_os = exe.as_os_str().to_owned();
    staged_os.push(".new");
    let staged = std::path::PathBuf::from(staged_os);
    let Some(tag) = rad_core::auto_update::staged_binary_update_tag() else {
        return Err("staged update has no recorded tag; refusing unverified apply".into());
    };
    let (target, _, _) = rad_core::auto_update::target_info().map_err(|e| e.to_string())?;
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    let asset = format!("rad-proxy-{target}{exe_ext}");
    let repo = option_env!("RADBYTE_RELEASE_REPOSITORY").unwrap_or("RadByte0/RadByte");
    let url = format!("https://github.com/{repo}/releases/download/{tag}/{asset}");
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(concat!("RadProxy/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    rad_core::auto_update::verify_staged_binary_checksum(&client, &url, &staged)
}

async fn try_hot_upgrade_handoff(state: &ProxyState) -> Result<(), String> {
    verify_pre_staged_update()?;
    if let Ok(current_exe) = std::env::current_exe() {
        match rad_core::hot_upgrade::backup_current_binary(&current_exe) {
            Ok(prev) => {
                tracing::info!(prev = %prev.display(), "backed up current binary before hot upgrade")
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to back up current binary before hot upgrade")
            }
        }
    }
    let exe = rad_core::auto_update::promote_staged_binary_on_disk()?;
    let passthrough_args: Vec<std::ffi::OsString> = {
        let mut out = Vec::new();
        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            if arg == "--hot-upgrade-fd" || arg == "--hot-upgrade-pipe" {
                let _ = args.next();
                continue;
            }
            out.push(arg);
        }
        out
    };
    #[cfg(unix)]
    {
        let snapshot = state.quiesce_and_export_upgrade(None).await;
        let encoded = snapshot.encode()?;
        let fd = proxy::upgrade::write_snapshot_memfd(&encoded)
            .map_err(|e| format!("write_snapshot_memfd: {e}"))?;
        let mut exec_args = passthrough_args;
        exec_args.push(std::ffi::OsString::from("--hot-upgrade-fd"));
        exec_args.push(std::ffi::OsString::from(fd.to_string()));
        rad_core::hot_upgrade::exec_with_etxtbsy_retry(&exe, &exec_args)
    }
    #[cfg(windows)]
    {
        use std::io::Write;
        let pipe_name = format!(
            r"\\.\pipe\radproxy-upgrade-{}-{}",
            std::process::id(),
            proxy::upgrade::random_token()
        );
        let mut child = std::process::Command::new(&exe)
            .args(&passthrough_args)
            .arg("--hot-upgrade-pipe")
            .arg(&pipe_name)
            .spawn()
            .map_err(|e| format!("spawn new binary: {e}"))?;
        let target_pid = child.id();
        let mut snapshot = state.quiesce_and_export_upgrade(Some(target_pid)).await;
        for sess in &mut snapshot.sessions {
            sess.client_wsa_protocol_info =
                proxy::upgrade::duplicate_wsa_socket(sess.client_fd as u64, target_pid)
                    .map_err(|e| format!("duplicate client socket: {e}"))?;
            sess.backend_wsa_protocol_info =
                proxy::upgrade::duplicate_wsa_socket(sess.backend_fd as u64, target_pid)
                    .map_err(|e| format!("duplicate backend socket: {e}"))?;
        }
        let encoded = snapshot.encode()?;
        let mut pipe_file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&pipe_name)
            .map_err(|e| {
                let _ = child.kill();
                format!("open upgrade pipe: {e}")
            })?;
        pipe_file.write_all(&encoded).map_err(|e| {
            let _ = child.kill();
            format!("write upgrade pipe: {e}")
        })?;
        drop(pipe_file);
        std::process::exit(0);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (state, exe);
        Err("hot-upgrade handoff not supported on this platform".to_owned())
    }
}

async fn apply_proxy_update_and_restart(
    state: &ProxyState,
    shutdown_tx: &tokio::sync::watch::Sender<bool>,
    accept_handle: Option<tokio::task::JoinHandle<()>>,
) {
    state.current_radons().disable_all();
    if let Err(err) = try_hot_upgrade_handoff(state).await {
        tracing::warn!(error = %err, "hot-upgrade socket handoff failed; falling back to transfer/restart");
        // Fail closed BEFORE shutting down: if the staged binary cannot
        // be verified (and was not already promoted+verified in this
        // process), stay on the running binary instead of exiting.
        if let Err(verr) = verify_pre_staged_update()
            && !rad_core::auto_update::promoted_in_process()
        {
            error!(error = %verr, "staged update failed verification; staying on current binary");
            return;
        }
        let _ = shutdown_tx.send(true);
        if let Some(handle) = accept_handle {
            let _ = handle.await;
        }
        let (transferred, kicked) =
            state.transfer_or_kick_all("Proxy is restarting to apply an update.");
        if transferred > 0 || kicked > 0 {
            info!(
                transferred,
                kicked, "notified online players before restart"
            );
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        if let Err(e) = rad_core::auto_update::apply_staged_binary_and_restart() {
            error!(error = %e, "failed to apply staged update");
        }
    }
}

/// Bounded grace period for kicked sessions to flush their disconnect
/// packets and unregister before process teardown (kicks are delivered
/// through the per-session control channels).
async fn drain_sessions(state: &ProxyState) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while state
        .online_players
        .load(std::sync::atomic::Ordering::Relaxed)
        > 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let remaining = state
        .online_players
        .load(std::sync::atomic::Ordering::Relaxed);
    if remaining > 0 {
        tracing::warn!(
            remaining,
            "shutdown drain timed out; closing remaining sessions on exit"
        );
    }
}

async fn run_control_loop(
    state: Arc<ProxyState>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    mut accept_handle: Option<tokio::task::JoinHandle<()>>,
    rad_cfg_path: std::path::PathBuf,
) {
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    rad_core::console_ui::spawn_command_reader(move |line| cmd_tx.send(line).is_ok());
    let mut auto_restart_poll = tokio::time::interval(std::time::Duration::from_secs(2));
    auto_restart_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = auto_restart_poll.tick() => {
                let online_players = usize::try_from(state.online_players.load(Ordering::Relaxed)).unwrap_or(0);
                if rad_core::auto_update::should_auto_restart_now(&rad_cfg_path, online_players) {
                    info!(online_players, "auto-update threshold met; restarting RadProxy to apply update...");
                    apply_proxy_update_and_restart(&state, &shutdown_tx, accept_handle.take()).await;
                    break;
                }
            }
            Some(line) = cmd_rx.recv() => {
                let cmd = line.trim();
                ConsoleUi::echo_command(cmd);
                if cmd.eq_ignore_ascii_case("rp update") || cmd.eq_ignore_ascii_case("update") {
                    info!(
                        "{}",
                        rad_core::app::launcher::format_update_checking(
                            "RadProxy",
                            env!("CARGO_PKG_VERSION")
                        )
                    );
                    let outcome = if rad_core::auto_update::has_staged_binary_update() {
                        let tag = rad_core::auto_update::staged_binary_update_tag()
                            .unwrap_or_else(|| "staged".to_owned());
                        Ok(rad_core::auto_update::UpdateCheckOutcome::Staged { tag })
                    } else {
                        tokio::task::spawn_blocking(auto_update::check_and_stage_detailed)
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()))
                    };
                    match outcome {
                        Ok(rad_core::auto_update::UpdateCheckOutcome::Staged { tag }) => {
                            info!(
                                "{}",
                                rad_core::app::launcher::format_update_found("RadProxy", &tag)
                            );
                            state.notify_admins(
                                &rad_core::app::launcher::format_update_chat("RadProxy", &tag),
                            );
                            apply_proxy_update_and_restart(&state, &shutdown_tx, accept_handle.take()).await;
                            break;
                        }
                        Ok(rad_core::auto_update::UpdateCheckOutcome::Building { tag, asset }) => {
                            info!(
                                "{}",
                                rad_core::app::launcher::format_update_building(
                                    "RadProxy",
                                    &tag,
                                    &asset
                                )
                            );
                            state.set_available_update(&tag);
                        }
                        Ok(rad_core::auto_update::UpdateCheckOutcome::UpToDate) => {
                            info!(
                                "{}",
                                rad_core::app::launcher::format_update_up_to_date(
                                    "RadProxy",
                                    env!("CARGO_PKG_VERSION")
                                )
                            );
                        }
                        Err(e) => {
                            tracing::warn!(
                                "{}",
                                rad_core::app::launcher::format_update_failed("RadProxy", &e)
                            );
                        }
                    }
                } else if handle_console_command(cmd, &state) {
                    state.kick_all("Proxy is shutting down.");
                    drain_sessions(&state).await;
                    state.current_radons().disable_all();
                    let _ = shutdown_tx.send(true);
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                info!("shutting down RadProxy");
                state.kick_all("Proxy is shutting down.");
                drain_sessions(&state).await;
                state.current_radons().disable_all();
                let _ = shutdown_tx.send(true);
                break;
            }
        }
    }
}

#[cfg(unix)]
#[cfg(unix)]
fn bind_reuseport_listener(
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
    sock.set_reuse_port(true)?;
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

#[cfg(not(unix))]
fn bind_single_listener(bind_addr: std::net::SocketAddr) -> std::io::Result<TcpListener> {
    let domain = if bind_addr.is_ipv4() {
        socket2::Domain::IPV4
    } else {
        socket2::Domain::IPV6
    };
    let sock = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    sock.set_reuse_address(true)?;
    sock.set_nonblocking(true)?;
    sock.bind(&bind_addr.into())?;
    sock.listen(4096)?;
    let std_listener: std::net::TcpListener = sock.into();
    TcpListener::from_std(std_listener)
}

fn handle_console_command(cmd: &str, state: &ProxyState) -> bool {
    match cmd {
        "" => false,
        "help" => {
            info!(
                "{}",
                rad_core::app::launcher::format_console_help(
                    rad_core::app::launcher::LauncherKind::Proxy,
                    &[
                        "glist",
                        "servers",
                        "addserver <name> <ip:port>",
                        "delserver <name>",
                        "ban <player>",
                        "unban <player>",
                        "ban-ip <ip>",
                        "unban-ip <ip>",
                        "whitelist <on|off|add <player>|remove <player>|list>",
                        "radons",
                        "alert <msg>",
                        "send <player|all> <server>",
                        "kick <player> [reason]",
                        "maintenance <on|off>",
                        "reload",
                        "stats",
                        "ping",
                    ],
                )
            );
            false
        }
        "version" | "rp version" | "radproxy version" => {
            info!(
                "{}",
                rad_core::app::launcher::format_version_line(
                    rad_core::app::launcher::LauncherKind::Proxy,
                    env!("CARGO_PKG_VERSION")
                )
            );
            false
        }
        "status" | "glist" | "tps" | "mspt" => {
            let snap = state.metrics.snapshot();
            let online = state.online_players.load(Ordering::Relaxed);
            info!(
                online,
                total_connections = snap.total_connections,
                status_pings = snap.status_pings,
                blocked_by_filter = snap.blocked_by_filter,
                blocked_by_radon = snap.blocked_by_radon,
                server_switches = snap.server_switches,
                "RadProxy status"
            );
            false
        }
        "radons" => {
            let cfg = state.current_config();
            let radons = state.current_radons();
            let list = radons.list();
            if list.is_empty() {
                info!("no radons loaded in {}", cfg.radons_dir);
            } else {
                for (name, version) in list {
                    info!(name, version, "loaded radon");
                }
            }
            false
        }
        "servers" => {
            let cfg = state.current_config();
            if cfg.servers.is_empty() {
                info!("no named [servers] configured in rad.toml");
            } else {
                for (name, addr) in &cfg.servers {
                    info!(name = %name, %addr, "configured backend server");
                }
            }
            false
        }
        "reload" | "rp reload" | "radproxy reload" => {
            match state.reload_current() {
                Ok(radon_count) => {
                    info!(radons = radon_count, "reloaded proxy config and radons");
                }
                Err(err) => {
                    error!(%err, "failed to reload proxy config");
                }
            }
            false
        }
        "stop" | "exit" => {
            info!("stopping RadProxy via console");
            true
        }
        other => {
            if let Some(rest) = other.strip_prefix("addserver ") {
                let mut parts = rest.split_whitespace();
                let parsed = match (parts.next(), parts.next(), parts.next()) {
                    (Some(name), Some(ip), Some(port)) => format!("{ip}:{port}")
                        .parse::<std::net::SocketAddr>()
                        .map(|addr| (name, addr)),
                    (Some(name), Some(addr_str), None) => addr_str
                        .parse::<std::net::SocketAddr>()
                        .map(|addr| (name, addr)),
                    _ => {
                        info!(
                            "usage: addserver <name> <ip> <port>  (or addserver <name> <ip:port>)"
                        );
                        return false;
                    }
                };
                match parsed {
                    Ok((name, addr)) => {
                        if let Err(err) =
                            config::upsert_proxy_server(state.config_path(), name, Some(addr))
                        {
                            error!(%err, "failed to save server");
                        } else if let Err(err) = state.reload_current() {
                            error!(%err, "failed to reload proxy config");
                        } else {
                            info!(server = name, %addr, "added backend server and reloaded");
                        }
                    }
                    Err(err) => info!(%err, "usage: addserver <name> <ip> <port>"),
                }
                return false;
            }
            if let Some(rest) = other.strip_prefix("delserver ") {
                let name = rest.trim();
                if !name.is_empty() {
                    match config::upsert_proxy_server(state.config_path(), name, None) {
                        Ok(true) => {
                            if let Err(err) = state.reload_current() {
                                error!(%err, "failed to reload proxy config");
                            } else {
                                info!(server = name, "removed backend server and reloaded");
                            }
                        }
                        Ok(false) => info!(server = name, "server not found in [servers]"),
                        Err(err) => error!(%err, "failed to remove server"),
                    }
                    return false;
                }
            }
            if let Some(player) = other.strip_prefix("ban ") {
                let player = player.trim();
                if !player.is_empty() {
                    match config::set_player_ban(state.config_path(), player, true) {
                        Ok(true) => {
                            let _ = state.reload_current();
                            state.kick_player(player, "You are banned from this proxy.");
                            info!(player, "banned player and saved config");
                        }
                        Ok(false) => info!(player, "player is already banned"),
                        Err(err) => error!(%err, "failed to ban player"),
                    }
                    return false;
                }
            }
            if let Some(player) = other.strip_prefix("unban ") {
                let player = player.trim();
                if !player.is_empty() {
                    match config::set_player_ban(state.config_path(), player, false) {
                        Ok(true) => {
                            let _ = state.reload_current();
                            info!(player, "unbanned player and saved config");
                        }
                        Ok(false) => info!(player, "player was not banned"),
                        Err(err) => error!(%err, "failed to unban player"),
                    }
                    return false;
                }
            }
            if let Some(ip) = other.strip_prefix("ban-ip ") {
                let ip = ip.trim();
                if !ip.is_empty() {
                    match config::set_ip_ban(state.config_path(), ip, true) {
                        Ok(true) => match state.reload_current() {
                            Ok(_) => info!(ip, "banned IP and saved config"),
                            Err(err) => error!(%err, "banned IP written but reload failed"),
                        },
                        Ok(false) => info!(ip, "IP is already banned"),
                        Err(err) => error!(%err, "failed to ban IP"),
                    }
                    return false;
                }
            }
            if let Some(ip) = other.strip_prefix("unban-ip ") {
                let ip = ip.trim();
                if !ip.is_empty() {
                    match config::set_ip_ban(state.config_path(), ip, false) {
                        Ok(true) => match state.reload_current() {
                            Ok(_) => info!(ip, "unbanned IP and saved config"),
                            Err(err) => error!(%err, "unbanned IP written but reload failed"),
                        },
                        Ok(false) => info!(ip, "IP was not banned"),
                        Err(err) => error!(%err, "failed to unban IP"),
                    }
                    return false;
                }
            }
            if other.eq_ignore_ascii_case("stats") {
                let snap = state.metrics.snapshot();
                let avg_rtt = state.metrics.average_rtt_ms();
                info!(
                    online = state.online_players.load(Ordering::Relaxed),
                    held = snap.held_sessions,
                    bytes_in = snap.bytes_in,
                    bytes_out = snap.bytes_out,
                    packets_in = snap.packets_in,
                    packets_out = snap.packets_out,
                    avg_rtt_ms = avg_rtt,
                    "proxy stats"
                );
            } else if other.eq_ignore_ascii_case("ping") {
                info!(
                    avg_rtt_ms = state.metrics.average_rtt_ms(),
                    "proxy average RTT"
                );
            } else if let Some(rest) = other.strip_prefix("maintenance ") {
                let mut parts = rest.split_whitespace();
                match parts.next() {
                    Some("on") => match config::set_maintenance_mode(state.config_path(), true) {
                        Ok(changed) => {
                            if changed {
                                let _ = state.reload_current();
                            }
                            info!("proxy maintenance mode enabled");
                        }
                        Err(err) => error!(%err, "failed to enable maintenance mode"),
                    },
                    Some("off") => match config::set_maintenance_mode(state.config_path(), false) {
                        Ok(changed) => {
                            if changed {
                                let _ = state.reload_current();
                            }
                            info!("proxy maintenance mode disabled");
                        }
                        Err(err) => error!(%err, "failed to disable maintenance mode"),
                    },
                    _ => info!("usage: maintenance <on|off>"),
                }
            } else if let Some(rest) = other.strip_prefix("whitelist ") {
                let mut parts = rest.split_whitespace();
                match parts.next() {
                    Some("on") => match config::set_whitelist_enabled(state.config_path(), true) {
                        Ok(changed) => {
                            if changed {
                                let _ = state.reload_current();
                            }
                            info!("proxy whitelist enabled");
                        }
                        Err(err) => error!(%err, "failed to enable whitelist"),
                    },
                    Some("off") => {
                        match config::set_whitelist_enabled(state.config_path(), false) {
                            Ok(changed) => {
                                if changed {
                                    let _ = state.reload_current();
                                }
                                info!("proxy whitelist disabled");
                            }
                            Err(err) => error!(%err, "failed to disable whitelist"),
                        }
                    }
                    Some("add") => {
                        if let Some(player) = parts.next() {
                            match config::set_whitelist_player(state.config_path(), player, true) {
                                Ok(true) => {
                                    let _ = state.reload_current();
                                    info!(player, "added player to whitelist");
                                }
                                Ok(false) => info!(player, "player is already whitelisted"),
                                Err(err) => error!(%err, "failed to add player to whitelist"),
                            }
                            return false;
                        }
                    }
                    Some("remove") => {
                        if let Some(player) = parts.next() {
                            match config::set_whitelist_player(state.config_path(), player, false) {
                                Ok(true) => {
                                    let _ = state.reload_current();
                                    info!(player, "removed player from whitelist");
                                }
                                Ok(false) => info!(player, "player was not whitelisted"),
                                Err(err) => error!(%err, "failed to remove player from whitelist"),
                            }
                            return false;
                        }
                    }
                    Some("list") => {
                        let cfg = state.current_config();
                        info!(
                            enabled = cfg.whitelist_enabled,
                            players = ?cfg.whitelist,
                            "proxy whitelist"
                        );
                        return false;
                    }
                    _ => {
                        info!("usage: whitelist <on|off|add <player>|remove <player>|list>");
                        return false;
                    }
                }
                return false;
            }
            if let Some(msg) = other.strip_prefix("alert ") {
                let count = state.alert_all(&format!("[Alert] {}", msg.trim()));
                info!(recipients = count, "sent global alert");
                return false;
            }
            if let Some(rest) = other.strip_prefix("send ") {
                let mut parts = rest.split_whitespace();
                if let (Some(target), Some(server)) = (parts.next(), parts.next()) {
                    let cfg = state.current_config();
                    if let Some(&addr) = cfg.servers.get(server) {
                        if target.eq_ignore_ascii_case("all") {
                            let count = state.send_all(server, addr);
                            info!(count, server, "sent all players");
                        } else if state.send_player(target, server, addr) {
                            info!(player = target, server, "sent player");
                        } else {
                            info!(player = target, "player not online");
                        }
                    } else {
                        info!(server, "unknown server in rad.toml");
                    }
                    return false;
                }
            }
            if let Some(rest) = other.strip_prefix("kick ") {
                let rest = rest.trim();
                let (target, reason) = rest
                    .split_once(char::is_whitespace)
                    .map(|(t, r)| (t, r.trim()))
                    .unwrap_or((rest, "Kicked by console."));
                if state.kick_player(target, reason) {
                    info!(player = target, reason, "kicked player");
                } else {
                    info!(player = target, "player not online");
                }
                return false;
            }
            info!(command = other, "unknown command (type 'help')");
            false
        }
    }
}

/// Per-peer GameSpy4 challenge tokens: a fresh random token per
/// challenge request, kept until expiry (the previous deterministic
/// `secret XOR peer_port` token was predictable for anyone who learned
/// one token for a port). Bounded: expired entries are evicted on
/// insert, and the earliest-expiring entry is dropped at the cap.
struct QueryChallengeStore {
    entries: std::collections::HashMap<std::net::SocketAddr, (i32, std::time::Instant)>,
}

const QUERY_CHALLENGE_TTL: std::time::Duration = std::time::Duration::from_secs(30);
const QUERY_CHALLENGE_MAX_ENTRIES: usize = 1024;

impl QueryChallengeStore {
    fn new() -> Self {
        Self {
            entries: std::collections::HashMap::new(),
        }
    }

    fn issue(&mut self, peer: std::net::SocketAddr, now: std::time::Instant) -> i32 {
        if self.entries.len() >= QUERY_CHALLENGE_MAX_ENTRIES {
            self.entries.retain(|_, (_, expiry)| *expiry > now);
            if self.entries.len() >= QUERY_CHALLENGE_MAX_ENTRIES
                && let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (_, expiry))| *expiry)
                    .map(|(peer, _)| *peer)
            {
                self.entries.remove(&oldest);
            }
        }
        let token = rand::random::<i32>();
        self.entries
            .insert(peer, (token, now + QUERY_CHALLENGE_TTL));
        token
    }

    fn verify(&mut self, peer: std::net::SocketAddr, token: i32, now: std::time::Instant) -> bool {
        let Some(&(expected, expiry)) = self.entries.get(&peer) else {
            return false;
        };
        if expiry <= now {
            self.entries.remove(&peer);
            return false;
        }
        crate::proxy::auth::constant_time_eq(&expected.to_be_bytes(), &token.to_be_bytes())
    }
}

async fn spawn_query_listener(addr: std::net::SocketAddr, state: Arc<ProxyState>) {
    let Ok(sock) = tokio::net::UdpSocket::bind(addr).await else {
        error!(%addr, "failed to bind GameSpy4 UDP query socket");
        return;
    };
    info!(%addr, "GameSpy4 UDP query listener started");
    let mut buf = [0u8; 1024];
    let mut challenges = QueryChallengeStore::new();
    loop {
        let Ok((len, peer)) = sock.recv_from(&mut buf).await else {
            continue;
        };
        if len < 7 || buf[0] != 0xFE || buf[1] != 0xFD {
            continue;
        }
        let pkt_type = buf[2];
        let session_id = &buf[3..7];
        match pkt_type {
            0x09 => {
                let token = challenges.issue(peer, std::time::Instant::now());
                let mut out = Vec::with_capacity(20);
                out.push(0x09);
                out.extend_from_slice(session_id);
                out.extend_from_slice(token.to_string().as_bytes());
                out.push(0);
                let _ = sock.send_to(&out, peer).await;
            }
            0x00 if len >= 11 => {
                let token = i32::from_be_bytes([buf[7], buf[8], buf[9], buf[10]]);
                if !challenges.verify(peer, token, std::time::Instant::now()) {
                    continue;
                }
                let cfg = state.current_config();
                let online = state
                    .online_players
                    .load(std::sync::atomic::Ordering::Relaxed);
                let mut out = Vec::with_capacity(512);
                out.push(0x00);
                out.extend_from_slice(session_id);
                if len >= 15 {
                    // Full stat response
                    out.extend_from_slice(b"splitnum\x00\x80\x00");
                    let plugins = if cfg.query_show_plugins {
                        format!("RadProxy {}", env!("CARGO_PKG_VERSION"))
                    } else {
                        String::new()
                    };
                    let pairs = [
                        ("hostname", cfg.motd.text.clone()),
                        ("gametype", "SMP".into()),
                        ("game_id", "MINECRAFT".into()),
                        ("version", "1.7.2+".into()),
                        ("plugins", plugins),
                        ("map", cfg.query_map.clone()),
                        ("numplayers", online.to_string()),
                        ("maxplayers", cfg.max_players.to_string()),
                        ("hostport", cfg.bind_addr.port().to_string()),
                        ("hostip", cfg.bind_addr.ip().to_string()),
                    ];
                    for (k, v) in pairs {
                        out.extend_from_slice(k.as_bytes());
                        out.push(0);
                        out.extend_from_slice(v.as_bytes());
                        out.push(0);
                    }
                    out.push(0);
                    out.extend_from_slice(b"\x01player_\x00\x00");
                    out.push(0);
                } else {
                    // Basic stat response
                    out.extend_from_slice(cfg.motd.text.as_bytes());
                    out.push(0);
                    out.extend_from_slice(b"SMP\x00");
                    out.extend_from_slice(cfg.query_map.as_bytes());
                    out.push(0);
                    out.extend_from_slice(online.to_string().as_bytes());
                    out.push(0);
                    out.extend_from_slice(cfg.max_players.to_string().as_bytes());
                    out.push(0);
                    out.extend_from_slice(&cfg.bind_addr.port().to_le_bytes());
                    out.extend_from_slice(cfg.bind_addr.ip().to_string().as_bytes());
                    out.push(0);
                }
                let _ = sock.send_to(&out, peer).await;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod query_challenge_tests {
    use super::*;

    fn peer(port: u16) -> std::net::SocketAddr {
        format!("127.0.0.1:{port}").parse().unwrap()
    }

    #[test]
    fn issued_token_verifies_for_issuing_peer_only() {
        let mut store = QueryChallengeStore::new();
        let now = std::time::Instant::now();
        let token = store.issue(peer(40001), now);

        assert!(store.verify(peer(40001), token, now));
        assert!(!store.verify(peer(40001), token.wrapping_add(1), now));
        assert!(
            !store.verify(peer(40002), token, now),
            "token must not verify from a different peer"
        );
    }

    #[test]
    fn issued_token_expires_after_ttl() {
        let mut store = QueryChallengeStore::new();
        let now = std::time::Instant::now();
        let token = store.issue(peer(40001), now);

        assert!(!store.verify(
            peer(40001),
            token,
            now + QUERY_CHALLENGE_TTL + std::time::Duration::from_secs(1)
        ));
    }

    #[test]
    fn store_stays_bounded_and_reissue_replaces() {
        let mut store = QueryChallengeStore::new();
        let now = std::time::Instant::now();
        for i in 0..(QUERY_CHALLENGE_MAX_ENTRIES as u32 + 64) {
            store.issue(peer(30000 + (i % 4000) as u16), now);
        }
        assert!(store.entries.len() <= QUERY_CHALLENGE_MAX_ENTRIES);

        let first = store.issue(peer(40001), now);
        let second = store.issue(peer(40001), now + std::time::Duration::from_secs(1));
        assert!(store.verify(peer(40001), second, now));
        if first != second {
            assert!(!store.verify(peer(40001), first, now));
        }
    }
}

#[cfg(test)]
mod worker_limit_tests {
    use super::*;

    #[test]
    fn cgroup_v2_cpu_max_parsing() {
        assert_eq!(parse_cgroup_v2_cpu_max("200000 100000"), Some(2.0));
        assert_eq!(parse_cgroup_v2_cpu_max("50000 100000\n"), Some(0.5));
        assert_eq!(parse_cgroup_v2_cpu_max("max 100000"), None);
        assert_eq!(parse_cgroup_v2_cpu_max("garbage"), None);
        assert_eq!(parse_cgroup_v2_cpu_max("200000 0"), None);
        assert_eq!(parse_cgroup_v2_cpu_max("200000 100000 extra"), None);
    }

    #[test]
    fn cgroup_v1_quota_parsing() {
        assert_eq!(parse_cgroup_v1_quota(200000, 100000), Some(2.0));
        assert_eq!(parse_cgroup_v1_quota(-1, 100000), None);
        assert_eq!(parse_cgroup_v1_quota(0, 100000), None);
        assert_eq!(parse_cgroup_v1_quota(200000, 0), None);
    }

    #[test]
    fn effective_worker_count_prefers_override_then_quota_with_floor() {
        // Explicit override wins within 1..=1024.
        assert_eq!(effective_worker_count(16, Some(2.0), Some(5)), 5);
        assert_eq!(effective_worker_count(16, Some(2.0), Some(0)), 1);
        assert_eq!(effective_worker_count(16, Some(2.0), Some(99999)), 1024);
        // Quota caps available parallelism, never below 2 workers.
        assert_eq!(effective_worker_count(16, Some(2.0), None), 2);
        assert_eq!(effective_worker_count(16, Some(0.5), None), 2);
        assert_eq!(effective_worker_count(16, Some(4.0), None), 4);
        // Quota above available cores cannot create more workers than cores.
        assert_eq!(effective_worker_count(4, Some(64.0), None), 4);
        // No quota -> OS parallelism.
        assert_eq!(effective_worker_count(16, None, None), 16);
    }
}

#[cfg(test)]
mod accept_backoff_tests {
    use super::*;

    #[test]
    fn eight_failures_double_from_50ms_to_a_2s_cap() {
        let mut backoff = AcceptBackoff::default();
        let waits: Vec<u128> = (0..8).map(|_| backoff.on_error().as_millis()).collect();
        assert_eq!(waits, vec![50, 100, 200, 400, 800, 1600, 2000, 2000]);
    }

    #[test]
    fn only_powers_of_two_are_logged() {
        let mut backoff = AcceptBackoff::default();
        let logged: Vec<u32> = (1..=8)
            .filter(|_| {
                backoff.on_error();
                backoff.should_log()
            })
            .collect();
        assert_eq!(logged, vec![1, 2, 4, 8]);
    }

    #[test]
    fn success_resets_the_first_wait_to_50ms() {
        let mut backoff = AcceptBackoff::default();
        for _ in 0..7 {
            backoff.on_error();
        }
        backoff.on_success();
        assert_eq!(backoff.on_error().as_millis(), 50);
    }
}
