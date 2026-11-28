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
use tracing::{error, info};

use crate::config::LimboConfig;
use crate::net::{LimboState, handle_connection};

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

struct LimboPackageProvider(Arc<LoadedVersionPackage>);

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

fn main() {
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
    let _console_ui = ConsoleUi::start("RadLimbo", env!("CARGO_PKG_VERSION"), "status, stop");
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
    auto_update::run_startup_auto_update(&rad_cfg_path);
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
    let state = Arc::new(LimboState::with_registry_provider(cfg, registry_provider));

    let listener = match bind_limbo_listener(bind_addr, tcp_fast_open) {
        Ok(l) => l,
        Err(e) => {
            error!(%bind_addr, error = %e, "failed to bind RadLimbo listener");
            exit_with_pause(1);
        }
    };

    let elapsed = startup_started.elapsed().as_secs_f64();
    info!(
        %bind_addr,
        ?forwarding,
        config = %cfg_path.display(),
        "Done ({elapsed:.2}s)! For help, type \"help\""
    );
    println!("Done ({elapsed:.2}s)! For help, type \"help\"");

    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    rad_core::console_ui::spawn_command_reader(move |line| cmd_tx.send(line).is_ok());

    loop {
        tokio::select! {
            Some(line) = cmd_rx.recv() => {
                let cmd = line.trim();
                ConsoleUi::echo_command(cmd);
                match cmd.to_ascii_lowercase().as_str() {
                    "stop" | "exit" | "quit" => {
                        info!("shutting down RadLimbo");
                        break;
                    }
                    "status" => {
                        info!(%bind_addr, ?forwarding, "RadLimbo online");
                    }
                    "update" => {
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
                                info!("applying update and restarting RadLimbo...");
                                drop(listener);
                                if let Err(e) =
                                    rad_core::auto_update::apply_staged_binary_and_restart()
                                {
                                    error!(error = %e, "failed to apply staged update");
                                }
                                break;
                            }
                            Ok(false) => {
                                info!("RadLimbo is already up to date");
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "failed to check or download RadLimbo update");
                            }
                        }
                    }
                    "help" | "?" => {
                        info!("commands: status, update, stop, help");
                    }
                    "" => {}
                    other => {
                        info!(command = other, "unknown command (try: status, update, stop, help)");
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
                        let st = Arc::clone(&state);
                        tokio::spawn(async move {
                            handle_connection(stream, peer_addr, st).await;
                        });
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
