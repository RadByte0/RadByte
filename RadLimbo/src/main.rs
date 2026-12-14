//! RadLimbo — ultra-lightweight Minecraft 26.3 (protocol 777) Limbo server.

#![warn(missing_docs)]

mod auto_update;
mod config;
mod net;

use std::path::Path;
use std::sync::Arc;

use mimalloc::MiMalloc;
use rad_core::cli::{exit_with_pause, print_startup_banner, resolve_config_path};
use rad_core::console_ui::{ConsoleUi, make_log_writer};
use rad_core::registry_provider::{
    BlockRegistryEntry, LoadedPackageRegistryProvider, RegistryProvider, RegistryProviderError,
    RegistryTagSet, TagDefinition, VersionMetadata,
};
use rad_core::version_package::LoadedVersionPackage;
use tokio::net::TcpListener;
use tracing::{debug, error, info};

use crate::config::LimboConfig;
use crate::net::{LimboState, handle_connection};

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

struct LimboPackageProvider(Arc<LoadedVersionPackage>);

/// Accepted TCP connections allowed per configured player slot.
///
/// Headroom above `max_players` covers status pings and in-flight logins
/// that have not claimed a player slot yet. The result is floored so small
/// servers still serve status pings, and capped at the RadProxy global
/// connection cap (8192) so a huge `max_players` cannot unbound tasks.
const CONNECTIONS_PER_PLAYER_SLOT: usize = 4;
const MIN_CONNECTION_LIMIT: usize = 16;
const MAX_CONNECTION_LIMIT: usize = 8192;

/// Concurrent RadLimbo `/metrics` HTTP connections admitted at once;
/// excess accepted streams are dropped immediately (plan B10).
const METRICS_MAX_CONNECTIONS: usize = 16;

/// Derives the global connection-semaphore size from `max_players`.
fn connection_limit(max_players: i32) -> usize {
    usize::try_from(max_players.max(1))
        .unwrap_or(usize::MAX)
        .saturating_mul(CONNECTIONS_PER_PLAYER_SLOT)
        .clamp(MIN_CONNECTION_LIMIT, MAX_CONNECTION_LIMIT)
}

impl RegistryProvider for LimboPackageProvider {
    fn metadata(&self) -> VersionMetadata {
        LoadedPackageRegistryProvider::new(&self.0).metadata()
    }
    fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
        LoadedPackageRegistryProvider::new(&self.0).block_by_name(name)
    }
    fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
        LoadedPackageRegistryProvider::new(&self.0).block_by_state(state)
    }
    fn item_by_name(&self, name: &str) -> Option<i32> {
        LoadedPackageRegistryProvider::new(&self.0).item_by_name(name)
    }
    fn item_name_by_id(&self, id: i32) -> Option<&str> {
        self.0.item_name_by_id(id)
    }
    fn entity_by_name(&self, name: &str) -> Option<i32> {
        LoadedPackageRegistryProvider::new(&self.0).entity_by_name(name)
    }
    fn menu_by_name(&self, name: &str) -> Option<i32> {
        LoadedPackageRegistryProvider::new(&self.0).menu_by_name(name)
    }
    fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
        LoadedPackageRegistryProvider::new(&self.0).block_tags()
    }
    fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
        LoadedPackageRegistryProvider::new(&self.0).item_tags()
    }
    fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
        LoadedPackageRegistryProvider::new(&self.0).core_registry_tags()
    }
}

/// Prints the unified `--help`/`-h` output shared by all RadByte binaries.
fn print_cli_help() {
    println!(
        "RadLimbo {}\n\nUsage: RadLimbo [OPTIONS]\n\nOptions:\n  --version, -V      Print version and exit\n  --help, -h         Print this help and exit\n  --config <path>    Load configuration from <path> (default: limbo.toml)\n  --check-config     Validate the configuration and exit without starting the server\n",
        env!("CARGO_PKG_VERSION")
    );
}

/// Whether `--check-config` was passed on the command line.
fn has_check_config_arg() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|arg| arg.to_string_lossy() == "--check-config")
}

/// Validates the limbo configuration without binding any listener: loads it
/// through the normal loader (which creates a default file when none exists
/// yet) and reports the result. Returns the process exit code.
fn check_limbo_config() -> i32 {
    let cfg_path = resolve_config_path("limbo.toml");
    let existed_before = cfg_path.exists();
    match LimboConfig::load_or_create(&cfg_path) {
        Ok(_) => {
            if existed_before {
                println!("RadLimbo: config OK ({})", cfg_path.display());
            } else {
                println!(
                    "RadLimbo: config OK ({}; no config existed, loader created a default)",
                    cfg_path.display()
                );
            }
            0
        }
        Err(err) => {
            eprintln!("RadLimbo: invalid config {}: {err}", cfg_path.display());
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
        println!("RadLimbo {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if has_check_config_arg() {
        std::process::exit(check_limbo_config());
    }
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .expect("failed to build tokio runtime")
        .block_on(async_main());
}

async fn async_main() {
    let startup_started = std::time::Instant::now();
    let _console_ui = ConsoleUi::start(
        "RadLimbo",
        env!("CARGO_PKG_VERSION"),
        &rad_core::app::launcher::format_console_hint(rad_core::app::launcher::LauncherKind::Limbo),
    );
    tracing_subscriber::fmt()
        .with_target(false)
        .with_writer(make_log_writer)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    print_startup_banner("RadLimbo", env!("CARGO_PKG_VERSION"), "");

    let cfg_path = resolve_config_path("limbo.toml");
    let rad_cfg_path = rad_core::auto_update::rad_properties_path_for(&cfg_path);
    rad_core::auto_update::ensure_rad_and_migrate_legacy(
        &cfg_path,
        &rad_cfg_path,
        &["server-port=", "forwarding-mode="],
    );
    if let Err(err) = rad_core::setup_ui::ensure_limbo_setup(&cfg_path) {
        error!(%err, "limbo setup cancelled");
        exit_with_pause(1);
    }
    let rad_cfg_for_update = rad_cfg_path.clone();
    let _ = tokio::task::spawn_blocking(move || {
        auto_update::run_startup_auto_update(&rad_cfg_for_update);
    })
    .await;
    auto_update::spawn_background_watcher(rad_cfg_path.clone());
    let cfg = match LimboConfig::load_or_create(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            error!(error = %e, path = %cfg_path.display(), "failed to load config");
            exit_with_pause(1);
        }
    };
    info!(config_version = crate::config::LIMBO_CONFIG_VERSION, config = %cfg_path.display(), "loaded config");

    let versions_dir = cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("versions");
    let registry_provider: Option<Arc<dyn RegistryProvider>> =
        if versions_dir.join(rad_core::MINECRAFT_VERSION).exists() {
            match LoadedVersionPackage::load_from_versions_dir(
                &versions_dir,
                rad_core::MINECRAFT_VERSION,
            ) {
                Ok(pkg) => {
                    info!(
                        version = rad_core::MINECRAFT_VERSION,
                        dir = %versions_dir.display(),
                        "loaded RadLimbo version data package"
                    );
                    Some(Arc::new(LimboPackageProvider(Arc::new(pkg))))
                }
                Err(e) => {
                    error!(
                        error = %e,
                        dir = %versions_dir.display(),
                        "invalid RadLimbo version data package; refusing startup"
                    );
                    exit_with_pause(1);
                }
            }
        } else {
            None
        };

    let bind_addr = cfg.bind_addr;
    let forwarding = cfg.forwarding_mode;
    let tcp_fast_open = cfg.tcp_fast_open;
    let metrics_bind_addr = cfg.metrics_bind_addr;
    // Global connection cap derived from the (startup) `max_players`;
    // a `reload` does not resize it, matching the fixed-at-startup cap
    // pattern used by RadProxy.
    let max_connections = connection_limit(cfg.max_players);
    let state = Arc::new(LimboState::with_registry_provider(cfg, registry_provider));

    if let Some(metrics_addr) = metrics_bind_addr {
        spawn_limbo_metrics_server(metrics_addr, Arc::clone(&state));
    }

    let listener = match bind_limbo_listener(bind_addr, tcp_fast_open) {
        Ok(l) => l,
        Err(e) => {
            error!(%bind_addr, error = %e, "failed to bind RadLimbo listener");
            exit_with_pause(1);
        }
    };

    let elapsed = startup_started.elapsed().as_secs_f64();
    let ready_line = rad_core::app::launcher::format_ready_line(elapsed);
    info!(
        %bind_addr,
        ?forwarding,
        config = %cfg_path.display(),
        "{ready_line}"
    );
    println!("{ready_line}");

    // Bound concurrent connection tasks (incl. half-open logins) like
    // RadProxy: each spawned task holds one owned permit for its whole
    // lifetime; when saturated, freshly accepted streams are dropped.
    let conn_semaphore = Arc::new(tokio::sync::Semaphore::new(max_connections));

    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    rad_core::console_ui::spawn_command_reader(move |line| cmd_tx.send(line).is_ok());
    let mut auto_restart_poll = tokio::time::interval(std::time::Duration::from_secs(2));
    auto_restart_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = auto_restart_poll.tick() => {
                let online_players = state
                    .online_players
                    .load(std::sync::atomic::Ordering::Relaxed);
                if rad_core::auto_update::should_auto_restart_now(&rad_cfg_path, online_players) {
                    info!(online_players, "auto-update threshold met; verifying staged RadLimbo update before restart...");
                    // Fail-closed apply-time verification (plan §1.4):
                    // never apply an unverified staged binary.
                    match tokio::task::spawn_blocking(auto_update::verify_staged_for_apply).await {
                        Ok(Ok(())) => {
                            drop(listener);
                            if let Err(e) = rad_core::auto_update::apply_staged_binary_and_restart() {
                                error!(error = %e, "failed to apply staged update");
                            }
                            break;
                        }
                        Ok(Err(e)) => {
                            error!(error = %e, "staged update verification failed; not applying");
                        }
                        Err(e) => {
                            error!(error = %e, "staged update verification task failed; not applying");
                        }
                    }
                }
            }
            Some(line) = cmd_rx.recv() => {
                let cmd = line.trim();
                ConsoleUi::echo_command(cmd);
                match cmd.to_ascii_lowercase().as_str() {
                    "stop" | "exit" | "quit" => {
                        info!("shutting down RadLimbo");
                        break;
                    }
                    "status" | "tps" | "mspt" => {
                        let online = state
                            .online_players
                            .load(std::sync::atomic::Ordering::Relaxed);
                        let total_connections = state
                            .total_connections
                            .load(std::sync::atomic::Ordering::Relaxed);
                        let status_pings = state
                            .status_pings
                            .load(std::sync::atomic::Ordering::Relaxed);
                        info!(
                            %bind_addr,
                            ?forwarding,
                            online,
                            total_connections,
                            status_pings,
                            "RadLimbo online"
                        );
                    }
                    "reload" | "rl reload" | "radlimbo reload" => {
                        let started = std::time::Instant::now();
                        match state.reload_from_disk(&cfg_path) {
                            Ok(()) => info!(
                                config = %cfg_path.display(),
                                elapsed_ms = started.elapsed().as_millis() as u64,
                                "Reload complete: limbo.properties and favicon reloaded"
                            ),
                            Err(e) => error!(error = %e, "failed to reload RadLimbo configuration"),
                        }
                    }
                    "radons" => {
                        let radons_dir = cfg_path
                            .parent()
                            .filter(|p| !p.as_os_str().is_empty())
                            .unwrap_or_else(|| Path::new("."))
                            .join("radons");
                        let targets = rad_core::auto_update::scan_radon_github_targets(&radons_dir);
                        if targets.is_empty() {
                            info!("RadLimbo does not execute WASM Radons (no Radon update manifests in {})", radons_dir.display());
                        } else {
                            for t in targets {
                                info!(id = %t.id, version = %t.version, repo = %t.repo, "radon manifest (update-tracked only; RadLimbo does not execute WASM Radons)");
                            }
                        }
                    }
                    "version" | "rl version" | "radlimbo version" => {
                        info!(
                            "{}",
                            rad_core::app::launcher::format_version_line(
                                rad_core::app::launcher::LauncherKind::Limbo,
                                env!("CARGO_PKG_VERSION")
                            )
                        );
                    }
                    "rl update" | "update" => {
                        let ready = if rad_core::auto_update::has_staged_binary_update() {
                            Ok(true)
                        } else {
                            match tokio::task::spawn_blocking(
                                auto_update::check_and_stage_in_background,
                            )
                            .await
                            {
                                Ok(Ok(Some(_))) => Ok(true),
                                Ok(Ok(None)) => Ok(false),
                                Ok(Err(e)) => Err(e),
                                Err(e) => Err(e.to_string()),
                            }
                        };
                        match ready {
                            Ok(true) => {
                                info!(
                                    "{}",
                                    rad_core::app::launcher::format_update_applying("RadLimbo")
                                );
                                // Fail-closed apply-time verification (plan §1.4).
                                match tokio::task::spawn_blocking(auto_update::verify_staged_for_apply).await {
                                    Ok(Ok(())) => {
                                        drop(listener);
                                        if let Err(e) =
                                            rad_core::auto_update::apply_staged_binary_and_restart()
                                        {
                                            error!(error = %e, "failed to apply staged update");
                                        }
                                        break;
                                    }
                                    Ok(Err(e)) => {
                                        error!(error = %e, "staged update verification failed; not applying");
                                    }
                                    Err(e) => {
                                        error!(error = %e, "staged update verification task failed; not applying");
                                    }
                                }
                            }
                            Ok(false) => {
                                info!(
                                    "{}",
                                    rad_core::app::launcher::format_update_up_to_date(
                                        "RadLimbo",
                                        env!("CARGO_PKG_VERSION")
                                    )
                                );
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "{}",
                                    rad_core::app::launcher::format_update_failed("RadLimbo", &e)
                                );
                            }
                        }
                    }
                    "help" | "?" => {
                        info!(
                            "{}",
                            rad_core::app::launcher::format_console_help(
                                rad_core::app::launcher::LauncherKind::Limbo,
                                &[
                                    "reload (aliases: rl reload, radlimbo reload)",
                                    "radons",
                                ],
                            )
                        );
                    }
                    "" => {}
                    other => {
                        info!(command = other, "unknown command (try: status, reload, radons, update, stop, help)");
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                info!("shutting down RadLimbo");
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer_addr)) => {
                        match Arc::clone(&conn_semaphore).try_acquire_owned() {
                            Ok(permit) => {
                                let st = Arc::clone(&state);
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    handle_connection(stream, peer_addr, st).await;
                                });
                            }
                            Err(_) => {
                                debug!(%peer_addr, "limbo connection cap reached; dropping connection");
                            }
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "accept error");
                    }
                }
            }
        }
    }
}

fn bind_limbo_listener(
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

fn spawn_limbo_metrics_server(bind_addr: std::net::SocketAddr, state: Arc<LimboState>) {
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncWriteExt;

    tokio::spawn(async move {
        let listener = match TcpListener::bind(bind_addr).await {
            Ok(l) => l,
            Err(err) => {
                error!(%bind_addr, %err, "failed to bind RadLimbo Prometheus metrics endpoint");
                return;
            }
        };
        info!(%bind_addr, "RadLimbo Prometheus /metrics endpoint listening");
        // Bound concurrent metrics connections (plan B10): excess
        // accepted streams are dropped instead of spawning tasks.
        let connections = Arc::new(tokio::sync::Semaphore::new(METRICS_MAX_CONNECTIONS));
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let Ok(permit) = Arc::clone(&connections).try_acquire_owned() else {
                continue;
            };
            let state = Arc::clone(&state);
            tokio::spawn(async move {
                let _permit = permit;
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
                // read from the live config per request so reloads rotate
                // it); /health stays unauthenticated (liveness only).
                let presented = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    read_metrics_authorization_token(&mut stream),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .flatten();
                if path == "/metrics"
                    && let Some(expected) = state.current_config().metrics_token.clone()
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
                        let online = state.online_players.load(Ordering::Relaxed);
                        let total = state.total_connections.load(Ordering::Relaxed);
                        let pings = state.status_pings.load(Ordering::Relaxed);
                        let body = format!(
                            "# HELP radlimbo_online_players Current players in RadLimbo.\n# TYPE radlimbo_online_players gauge\nradlimbo_online_players {online}\n# HELP radlimbo_total_connections Total accepted TCP connections.\n# TYPE radlimbo_total_connections counter\nradlimbo_total_connections {total}\n# HELP radlimbo_status_pings Total status ping requests.\n# TYPE radlimbo_status_pings counter\nradlimbo_status_pings {pings}\n"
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
/// `proxy::auth::constant_time_eq`): folds length difference and every
/// byte without early exit.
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
mod tests {
    use super::{
        bearer_token_from_header, connection_limit, constant_time_eq, metrics_authorized,
        read_metrics_authorization_token,
    };

    #[test]
    fn connection_limit_derives_from_max_players_with_floor_and_cap() {
        assert_eq!(connection_limit(1), 16);
        assert_eq!(connection_limit(0), 16);
        assert_eq!(connection_limit(-5), 16);
        assert_eq!(connection_limit(100), 400);
        assert_eq!(connection_limit(1000), 4000);
        assert_eq!(connection_limit(i32::MAX), 8192);
    }

    #[test]
    fn metrics_bearer_token_parsing_and_constant_time_authorization() {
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
    async fn reads_metrics_authorization_token_from_header_block() {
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
