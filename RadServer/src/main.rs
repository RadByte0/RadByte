//! RadServer — host launcher that verifies and dynamically loads the Minecraft version DLL.

#![warn(missing_docs)]

mod auto_update;
mod logic_watch;
mod version_download;
mod version_install;
mod version_selection;

use std::path::{Path, PathBuf};

use libloading::{Library, Symbol};
use mimalloc::MiMalloc;
use rad_core::cli::{exit_with_pause, print_startup_banner, resolve_config_path};
use rad_core::console_ui::{ConsoleUi, make_log_writer};
use rad_core::version_package::{
    LoadedVersionPackage, RAD_VERSION_ABI_VERSION, RAD_VERSION_OK, RadServerStartOptions,
    RadVersionInfo, VersionManifest,
};
use tracing::{error, info};

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

type FnAbiVersion = unsafe extern "C" fn() -> u32;
type FnVersionInfo = unsafe extern "C" fn(*mut RadVersionInfo) -> i32;
type FnRunServer = unsafe extern "C" fn(*const RadServerStartOptions) -> i32;

fn cstr_bytes_to_str(buf: &[u8]) -> &str {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..end]).unwrap_or("<invalid-utf8>")
}

/// Prints the unified `--help`/`-h` output shared by all RadByte binaries.
fn print_cli_help() {
    println!(
        "RadServer {}\n\nUsage: RadServer [OPTIONS]\n\nOptions:\n  --version, -V      Print version and exit\n  --help, -h         Print this help and exit\n  --config <path>    Load configuration from <path> (default: server.toml)\n  --check-config     Validate the configuration and exit without starting the server\n",
        env!("CARGO_PKG_VERSION")
    );
}

/// Whether `--check-config` was passed on the command line.
fn has_check_config_arg() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|arg| arg.to_string_lossy() == "--check-config")
}

/// Validates the server configuration without loading the version library or
/// opening any port. The host launcher itself does not parse `server.toml`
/// (the version DLL consumes it via `RadServerStartOptions`), so check mode
/// verifies the file exists and is syntactically valid: TOML for `.toml`
/// paths, `key=value` lines otherwise. Returns the process exit code.
fn check_server_config() -> i32 {
    let cfg_path = resolve_config_path("server.toml");
    let raw = match std::fs::read_to_string(&cfg_path) {
        Ok(raw) => raw,
        Err(err) => {
            eprintln!(
                "RadServer: cannot read config {}: {err}",
                cfg_path.display()
            );
            return 1;
        }
    };
    let is_toml = cfg_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
    let result: Result<(), String> = if is_toml {
        toml::from_str::<toml::Value>(&raw)
            .map(|_| ())
            .map_err(|e| e.to_string())
    } else {
        let mut invalid: Option<String> = None;
        for (index, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let valid = trimmed
                .split_once('=')
                .is_some_and(|(key, _)| !key.trim().is_empty());
            if !valid {
                invalid = Some(format!(
                    "line {} is not a key=value property: {trimmed}",
                    index + 1
                ));
                break;
            }
        }
        invalid.map_or(Ok(()), Err)
    };
    match result {
        Ok(()) => {
            println!("RadServer: config OK ({})", cfg_path.display());
            0
        }
        Err(err) => {
            eprintln!("RadServer: invalid config {}: {err}", cfg_path.display());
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
        println!("RadServer {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if has_check_config_arg() {
        std::process::exit(check_server_config());
    }
    tracing_subscriber::fmt()
        .with_target(false)
        .with_writer(make_log_writer)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    print_startup_banner("RadServer", env!("CARGO_PKG_VERSION"), "");

    let server_cfg_path = resolve_config_path("server.toml");
    let work_dir = server_cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let rad_cfg_path = rad_core::auto_update::rad_properties_path_for(&server_cfg_path);
    rad_core::auto_update::ensure_rad_and_migrate_legacy(
        &server_cfg_path,
        &rad_cfg_path,
        &["server-port=", "motd="],
    );
    let versions_dir = resolve_versions_dir(&server_cfg_path);

    if let Err(e) = version_install::ensure_installed_headless(work_dir, &versions_dir) {
        error!(error = %e, "version setup required before starting RadServer");
        exit_with_pause(1);
    }

    auto_update::run_startup_auto_update(&rad_cfg_path, work_dir, &versions_dir);

    let selected_version = match version_selection::load(&rad_cfg_path, &versions_dir) {
        Ok(version) => version,
        Err(e) => {
            error!(error = %e, "failed to select Minecraft version");
            exit_with_pause(1);
        }
    };
    let version_package =
        match LoadedVersionPackage::load_from_versions_dir(&versions_dir, &selected_version) {
            Ok(pkg) => pkg,
            Err(e) => {
                error!(
                    error = %e,
                    versions_dir = %versions_dir.display(),
                    "failed to load required Minecraft version package before opening port"
                );
                exit_with_pause(1);
            }
        };
    info!(
        mc_version = %version_package.manifest().game_version,
        protocol = version_package.manifest().protocol_version,
        "loaded Minecraft version package"
    );

    let lib_path = {
        if let Err(e) = version_download::install_missing(&version_package) {
            error!(error = %e, "failed to install missing version library");
            exit_with_pause(1);
        }

        let lib_path = match version_package.verify_and_resolve_library_path() {
            Ok(p) => p,
            Err(e) => {
                error!(
                    error = %e,
                    versions_dir = %versions_dir.display(),
                    mc_version = %version_package.manifest().game_version,
                    "failed to verify native Minecraft version library before opening port"
                );
                exit_with_pause(1);
            }
        };
        Some(lib_path)
    };
    let _ = version_selection::write_version_details(
        &rad_cfg_path,
        version_package.manifest(),
        &versions_dir,
    );

    let _console_ui = ConsoleUi::start(
        "RadServer",
        env!("CARGO_PKG_VERSION"),
        &rad_core::app::launcher::format_console_hint(
            rad_core::app::launcher::LauncherKind::Server,
        ),
    );

    let library = lib_path
        .as_ref()
        .map(|lib_path| match unsafe { Library::new(lib_path) } {
            Ok(lib) => lib,
            Err(e) => {
                error!(
                    error = %e,
                    library = %lib_path.display(),
                    "failed to load native Minecraft version library"
                );
                exit_with_pause(1);
            }
        });

    auto_update::spawn_background_watcher(rad_cfg_path.clone());

    let exit_code = match (library.as_ref(), lib_path.as_ref()) {
        (Some(library), Some(path)) => match launch_version_library(
            library,
            path,
            &server_cfg_path,
            &versions_dir,
            version_package.manifest(),
            &version_package.package_dir().join("version.json"),
        ) {
            Ok(code) => code,
            Err(msg) => {
                error!(library = %path.display(), "{msg}");
                1
            }
        },
        _ => {
            if let Some(path) = std::env::var_os("RADSERVER_LOGIC_DLL")
                && let Err(error) = logic_watch::watch(path.into())
            {
                error!(%error, "failed to start game logic watcher");
            }
            error!(
                versions_dir = %versions_dir.display(),
                mc_version = %version_package.manifest().game_version,
                "no version library found for selected Minecraft version"
            );
            1
        }
    };
    let update_marker = Path::new(".radserver.update");
    if exit_code == 0 && update_marker.is_file() {
        let _ = std::fs::remove_file(update_marker);
        drop(_console_ui);
        drop(library);
        // Stage both the RadServer binary and version library for update
        if let Err(e) = auto_update::stage_version_library_update(
            &rad_cfg_path,
            work_dir,
            &versions_dir,
            &version_package,
        ) {
            tracing::warn!(error = %e, "failed to stage version library update");
        }
        if let Err(e) = rad_core::auto_update::run_manual_launcher_update(
            "RadServer",
            env!("CARGO_PKG_VERSION"),
            concat!("RadServer/", env!("CARGO_PKG_VERSION")),
            "rad-server",
            "RadByte0/RadByte",
        ) {
            tracing::warn!(
                "{}",
                rad_core::app::launcher::format_update_failed("RadServer", &e)
            );
        }
    }
    if exit_code != 0 {
        exit_with_pause(exit_code);
    }
}

/// Verifies the loaded version library info matches the manifest.
/// Updates the manifest's `world_data_version` when `game_version` and `protocol_version` match
/// but `world_data_version` differs (auto-migration scenario).
fn verify_loaded_library_info(
    info: &RadVersionInfo,
    manifest: &VersionManifest,
    manifest_path: &Path,
) -> Result<(), String> {
    if info.struct_size as usize != std::mem::size_of::<RadVersionInfo>() {
        return Err(format!(
            "version library RadVersionInfo struct_size mismatch: got {}, expected {}",
            info.struct_size,
            std::mem::size_of::<RadVersionInfo>()
        ));
    }
    if info.abi_version != RAD_VERSION_ABI_VERSION {
        return Err(format!(
            "version library info ABI mismatch: got {}, expected {RAD_VERSION_ABI_VERSION}",
            info.abi_version
        ));
    }
    let game_version = cstr_bytes_to_str(&info.game_version);

    // Check for version mismatch (game_version or protocol_version mismatch = error)
    if game_version != manifest.game_version || info.protocol_version != manifest.protocol_version {
        return Err(format!(
            "version library mismatch: got {game_version} (protocol {}, data_version {}), manifest expects {} (protocol {}, data_version {})",
            info.protocol_version,
            info.world_data_version,
            manifest.game_version,
            manifest.protocol_version,
            manifest.world_data_version
        ));
    }

    // Auto-migrate world_data_version if it differs but game_version and protocol_version match
    if info.world_data_version != manifest.world_data_version {
        tracing::warn!(
            game_version = %manifest.game_version,
            old_world_data_version = manifest.world_data_version,
            new_world_data_version = info.world_data_version,
            "auto-updating world_data_version in manifest"
        );

        // Create a new manifest with updated world_data_version
        let mut updated_manifest = manifest.clone();
        updated_manifest.world_data_version = info.world_data_version;

        if let Ok(json_str) = serde_json::to_string_pretty(&updated_manifest) {
            if let Err(e) = std::fs::write(manifest_path, json_str) {
                tracing::warn!(manifest = %manifest_path.display(), error = %e, "failed to update manifest with new world_data_version");
            } else {
                info!(
                    manifest = %manifest_path.display(),
                    old_world_data_version = manifest.world_data_version,
                    new_world_data_version = info.world_data_version,
                    "updated manifest with new world_data_version"
                );
            }
        }
    }

    let target_os = cstr_bytes_to_str(&info.target_os);
    let target_arch = cstr_bytes_to_str(&info.target_arch);
    if target_os != std::env::consts::OS || target_arch != std::env::consts::ARCH {
        return Err(format!(
            "version library platform mismatch: got {target_os}/{target_arch}, host is {}/{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
    }
    Ok(())
}

fn launch_version_library(
    library: &Library,
    lib_path: &Path,
    cfg_path: &Path,
    versions_dir: &Path,
    manifest: &VersionManifest,
    manifest_path: &Path,
) -> Result<i32, String> {
    unsafe {
        let abi_fn: Symbol<'_, FnAbiVersion> = library
            .get(b"rad_version_abi_version\0")
            .map_err(|e| format!("missing symbol rad_version_abi_version: {e}"))?;
        let actual_abi = abi_fn();
        if actual_abi != RAD_VERSION_ABI_VERSION {
            return Err(format!(
                "version library ABI mismatch: got {actual_abi}, expected {RAD_VERSION_ABI_VERSION}"
            ));
        }

        let info_fn: Symbol<'_, FnVersionInfo> = library
            .get(b"rad_version_info\0")
            .map_err(|e| format!("missing symbol rad_version_info: {e}"))?;
        let mut info = RadVersionInfo {
            struct_size: 0,
            abi_version: 0,
            protocol_version: 0,
            world_data_version: 0,
            game_version: [0; 32],
            target_os: [0; 32],
            target_arch: [0; 32],
        };
        let info_rc = info_fn(&mut info);
        if info_rc != RAD_VERSION_OK {
            return Err(format!("rad_version_info failed with code {info_rc}"));
        }
        verify_loaded_library_info(&info, manifest, manifest_path)?;
        let game_version = cstr_bytes_to_str(&info.game_version);

        info!(
            library = %lib_path.display(),
            game_version,
            protocol = info.protocol_version,
            world_data_version = info.world_data_version,
            abi_version = info.abi_version,
            "loaded native Minecraft version library"
        );

        let run_fn: Symbol<'_, FnRunServer> = library
            .get(b"rad_version_run_server\0")
            .map_err(|e| format!("missing symbol rad_version_run_server: {e}"))?;

        let cfg_str = cfg_path.to_string_lossy();
        let ver_str = versions_dir.to_string_lossy();
        let opts = RadServerStartOptions {
            struct_size: std::mem::size_of::<RadServerStartOptions>() as u32,
            abi_version: RAD_VERSION_ABI_VERSION,
            config_path_ptr: cfg_str.as_ptr(),
            config_path_len: cfg_str.len(),
            versions_dir_ptr: ver_str.as_ptr(),
            versions_dir_len: ver_str.len(),
        };
        Ok(run_fn(&opts))
    }
}

fn resolve_versions_dir(cfg_path: &Path) -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--versions-dir"
            && let Some(val) = args.next()
        {
            return PathBuf::from(val);
        }
        if let Some(val) = arg.strip_prefix("--versions-dir=") {
            return PathBuf::from(val);
        }
    }
    if let Some(parent) = cfg_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let candidate = parent.join("versions");
        if candidate.exists() {
            return candidate;
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let candidate = exe_dir.join("versions");
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from("versions")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_cstr(s: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        let bytes = s.as_bytes();
        let len = bytes.len().min(31);
        out[..len].copy_from_slice(&bytes[..len]);
        out
    }

    fn sample_manifest() -> VersionManifest {
        VersionManifest {
            schema_version: 1,
            game_version: "26.3".to_owned(),
            protocol_version: 777,
            package_format_version: 1,
            world_data_version: 5023,
            source: "test".to_owned(),
            generated_utc: "2026-11-15T00:00:00Z".to_owned(),
            notes: None,
            library: None,
            files: Vec::new(),
        }
    }

    fn sample_info() -> RadVersionInfo {
        RadVersionInfo {
            struct_size: std::mem::size_of::<RadVersionInfo>() as u32,
            abi_version: RAD_VERSION_ABI_VERSION,
            protocol_version: 777,
            world_data_version: 5023,
            game_version: fixed_cstr("26.3"),
            target_os: fixed_cstr(std::env::consts::OS),
            target_arch: fixed_cstr(std::env::consts::ARCH),
        }
    }

    #[test]
    fn verify_loaded_library_info_accepts_match_and_rejects_mismatches() {
        let manifest = sample_manifest();
        let valid = sample_info();

        // Create a temp file for the manifest path (tests don't need actual persistence)
        let temp_dir = std::env::temp_dir();
        let manifest_path = temp_dir.join("test_manifest.json");
        {
            let _ = std::fs::File::create(&manifest_path);
        }

        // When game_version, protocol_version match but world_data_version differs, it should succeed and update
        let mut mismatched_data = valid;
        mismatched_data.world_data_version = 4791;
        assert!(verify_loaded_library_info(&mismatched_data, &manifest, &manifest_path).is_ok());

        // Clean up
        let _ = std::fs::remove_file(&manifest_path);

        // Test that bad values are rejected
        let mut bad_abi = sample_info();
        bad_abi.abi_version = RAD_VERSION_ABI_VERSION + 1;
        assert!(verify_loaded_library_info(&bad_abi, &manifest, &manifest_path).is_err());

        let mut bad_ver = sample_info();
        bad_ver.game_version = fixed_cstr("26.4");
        assert!(verify_loaded_library_info(&bad_ver, &manifest, &manifest_path).is_err());

        let mut bad_proto = sample_info();
        bad_proto.protocol_version = 778;
        assert!(verify_loaded_library_info(&bad_proto, &manifest, &manifest_path).is_err());

        let mut bad_os = sample_info();
        bad_os.target_os = fixed_cstr("plan9");
        assert!(verify_loaded_library_info(&bad_os, &manifest, &manifest_path).is_err());
    }
}
