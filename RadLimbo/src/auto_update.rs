//! Automatic startup updater for `RadLimbo`.

use std::path::Path;
use std::time::Duration;

use rad_core::api_runtime::api_target_info;
use rad_core::auto_update::{
    apply_staged_binary_and_restart, check_and_stage_launcher_update, check_and_update_radons,
    cleanup_old_binary, cleanup_stale_staged_update, fetch_latest_release_tag,
    format_newer_version_notice, is_auto_update_enabled, is_auto_update_launcher_enabled,
    is_auto_update_radons_enabled, spawn_launcher_update_watcher, stage_binary_update_from_reader,
    verify_pre_staged_update, verify_staged_binary_checksum,
};

fn release_repo() -> &'static str {
    option_env!("RADBYTE_RELEASE_REPOSITORY").unwrap_or("RadByte0/RadByte")
}

/// Re-verifies the staged binary against the recorded release tag
/// (fail-closed, plan §1.4) before any apply path in `main` may
/// call `apply_staged_binary_and_restart`.
pub fn verify_staged_for_apply() -> Result<(), String> {
    verify_pre_staged_update(
        concat!("RadLimbo/", env!("CARGO_PKG_VERSION")),
        "rad-limbo",
        release_repo(),
    )
}

/// Checks GitHub Releases for a newer `RadLimbo` launcher when enabled.
pub fn run_startup_auto_update(cfg_path: &Path) {
    cleanup_old_binary();
    cleanup_stale_staged_update(env!("CARGO_PKG_VERSION"));
    let repo = release_repo();
    if !is_auto_update_enabled(cfg_path) {
        std::thread::spawn(move || {
            let Ok(client) = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(5))
                .user_agent(concat!("RadLimbo/", env!("CARGO_PKG_VERSION")))
                .build()
            else {
                return;
            };
            if let Ok(latest_tag) = fetch_latest_release_tag(&client, repo)
                && let Some(msg) = format_newer_version_notice(
                    "RadLimbo",
                    env!("CARGO_PKG_VERSION"),
                    &latest_tag,
                    repo,
                )
            {
                tracing::warn!("{msg}");
            }
        });
        return;
    }
    let Ok((target, _, _)) = api_target_info() else {
        return;
    };
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .user_agent(concat!("RadLimbo/", env!("CARGO_PKG_VERSION")))
        .build()
    else {
        return;
    };
    let latest_tag = match fetch_latest_release_tag(&client, repo) {
        Ok(tag) => tag,
        Err(e) => {
            tracing::debug!(error = %e, "startup update check failed");
            return;
        }
    };
    let has_newer = if let Some(msg) =
        format_newer_version_notice("RadLimbo", env!("CARGO_PKG_VERSION"), &latest_tag, repo)
    {
        tracing::warn!("{msg}");
        true
    } else {
        false
    };
    let dl_client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("RadLimbo/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| client.clone());

    if is_auto_update_launcher_enabled(cfg_path) && has_newer {
        let asset = format!("rad-limbo-{target}{exe_ext}");
        let url = format!("https://github.com/{repo}/releases/download/{latest_tag}/{asset}");
        match dl_client
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
        {
            Ok(resp) => {
                match stage_binary_update_from_reader(resp, 64 * 1024 * 1024, Some(&latest_tag)) {
                    Err(e) => {
                        tracing::warn!(error = %e, "RadLimbo update download failed");
                    }
                    Ok(staged) => match verify_staged_binary_checksum(&dl_client, &url, &staged) {
                        Ok(()) => {
                            // Re-verify at apply time (§1.4) before applying.
                            match verify_pre_staged_update(
                                concat!("RadLimbo/", env!("CARGO_PKG_VERSION")),
                                "rad-limbo",
                                repo,
                            ) {
                                Ok(()) => {
                                    tracing::info!(tag = %latest_tag, "auto-updated RadLimbo; restarting");
                                    if let Err(e) = apply_staged_binary_and_restart() {
                                        tracing::warn!(error = %e, "RadLimbo self-update failed");
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e, "RadLimbo apply-time verification failed; not applying")
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "RadLimbo update checksum verification failed; not applying")
                        }
                    },
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, %url, "failed to download RadLimbo update");
            }
        }
    }

    if is_auto_update_radons_enabled(cfg_path) {
        let radons_dir = cfg_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("radons");
        check_and_update_radons(&client, &dl_client, &radons_dir);
    }
}

/// Downloads and stages a newer `RadLimbo` binary in the background while running.
pub fn check_and_stage_in_background() -> Result<Option<String>, String> {
    check_and_stage_launcher_update(
        env!("CARGO_PKG_VERSION"),
        concat!("RadLimbo/", env!("CARGO_PKG_VERSION")),
        "rad-limbo",
        release_repo(),
    )
}

/// Spawns a background watcher that checks for updates at the configured interval while running.
pub fn spawn_background_watcher(cfg_path: std::path::PathBuf) {
    spawn_launcher_update_watcher(
        cfg_path,
        env!("CARGO_PKG_VERSION"),
        concat!("RadLimbo/", env!("CARGO_PKG_VERSION")),
        "rad-limbo",
        release_repo(),
        "update downloaded in background; type 'update' to restart and apply",
        None,
    );
}
