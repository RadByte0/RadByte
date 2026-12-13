//! Automatic startup updater for `RadProxy` and `RadAPI` runtimes.

use std::path::Path;
use std::time::Duration;

use rad_core::api_runtime::{api_library_filename, api_release_asset_name, api_target_info};
use rad_core::auto_update::{
    apply_staged_binary_and_restart, check_and_stage_launcher_update, check_and_update_radons,
    cleanup_old_binary, cleanup_stale_staged_update, fetch_latest_release_tag,
    format_newer_version_notice, is_auto_update_enabled, is_auto_update_launcher_enabled,
    is_auto_update_radapi_enabled, is_auto_update_radons_enabled, should_update_to_tag,
    spawn_launcher_update_watcher, stage_binary_update_from_reader, stream_reader_to_file,
    verify_pre_staged_update, verify_staged_binary_checksum,
};

fn release_repo() -> &'static str {
    option_env!("RADBYTE_RELEASE_REPOSITORY").unwrap_or("RadByte0/RadByte")
}

/// Checks GitHub Releases for newer `RadProxy` and `RadAPI` updates when enabled.
pub fn run_startup_auto_update(cfg_path: &Path, work_dir: &Path) {
    cleanup_old_binary();
    cleanup_stale_staged_update(env!("CARGO_PKG_VERSION"));
    let repo = release_repo();
    if !is_auto_update_enabled(cfg_path) {
        std::thread::spawn(move || {
            let Ok(client) = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(5))
                .user_agent(concat!("RadProxy/", env!("CARGO_PKG_VERSION")))
                .build()
            else {
                return;
            };
            if let Ok(latest_tag) = fetch_latest_release_tag(&client, repo)
                && let Some(msg) = format_newer_version_notice(
                    "RadProxy",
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
        .user_agent(concat!("RadProxy/", env!("CARGO_PKG_VERSION")))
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
        format_newer_version_notice("RadProxy", env!("CARGO_PKG_VERSION"), &latest_tag, repo)
    {
        tracing::warn!("{msg}");
        true
    } else {
        false
    };
    let dl_client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("RadProxy/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| client.clone());

    if is_auto_update_launcher_enabled(cfg_path) && has_newer {
        let asset = format!("rad-proxy-{target}{exe_ext}");
        let url = format!("https://github.com/{repo}/releases/download/{latest_tag}/{asset}");
        match dl_client
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
        {
            Ok(resp) => {
                match stage_binary_update_from_reader(resp, 64 * 1024 * 1024, Some(&latest_tag)) {
                    Err(e) => {
                        tracing::warn!(error = %e, "RadProxy update download failed");
                    }
                    Ok(staged) => match verify_staged_binary_checksum(&dl_client, &url, &staged) {
                        Ok(()) => {
                            // Re-verify at apply time (§1.4) before applying.
                            match verify_pre_staged_update(
                                concat!("RadProxy/", env!("CARGO_PKG_VERSION")),
                                "rad-proxy",
                                repo,
                            ) {
                                Ok(()) => {
                                    tracing::info!(tag = %latest_tag, "auto-updated RadProxy; restarting");
                                    if let Err(e) = apply_staged_binary_and_restart() {
                                        tracing::warn!(error = %e, "RadProxy self-update failed");
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e, "RadProxy apply-time verification failed; not applying")
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "RadProxy update checksum verification failed; not applying")
                        }
                    },
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, %url, "failed to download RadProxy update");
            }
        }
    }

    let api_dir = work_dir.join("apis").join("v1");
    let api_tag_marker = api_dir.join(".release_tag");
    let current_api_tag = std::fs::read_to_string(&api_tag_marker).unwrap_or_default();
    if is_auto_update_radapi_enabled(cfg_path)
        && api_dir.is_dir()
        // §4.3 anti-downgrade: strictly newer tags only.
        && should_update_to_tag(current_api_tag.trim(), latest_tag.trim())
        && let (Ok(asset), Ok(local_name)) = (api_release_asset_name(1), api_library_filename(1))
    {
        let url = format!("https://github.com/{repo}/releases/download/{latest_tag}/{asset}");
        if let Ok(resp) = dl_client
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
        {
            let dest = api_dir.join(local_name);
            // Download to a staging file and verify BEFORE replacing the
            // installed runtime: a checksum failure must leave the
            // previously working library untouched.
            let staging = dest.with_extension("download");
            if stream_reader_to_file(resp, &staging, 32 * 1024 * 1024, false).is_ok() {
                match verify_staged_binary_checksum(&dl_client, &url, &staging) {
                    Ok(()) => match std::fs::rename(&staging, &dest) {
                        Ok(()) => {
                            let _ = std::fs::write(&api_tag_marker, &latest_tag);
                            tracing::info!(tag = %latest_tag, "auto-updated RadAPI v1 runtime");
                        }
                        Err(e) => {
                            let _ = std::fs::remove_file(&staging);
                            tracing::warn!(error = %e, "failed to install verified RadAPI runtime");
                        }
                    },
                    Err(e) => {
                        tracing::warn!(error = %e, "RadAPI runtime checksum verification failed; keeping previous runtime");
                    }
                }
            }
        }
    }

    if is_auto_update_radons_enabled(cfg_path) {
        check_and_update_radons(&client, &dl_client, &work_dir.join("radons"));
    }
}

/// Downloads and stages a newer `RadProxy` binary in the background while running.
#[allow(dead_code)]
pub fn check_and_stage_in_background() -> Result<Option<String>, String> {
    check_and_stage_launcher_update(
        env!("CARGO_PKG_VERSION"),
        concat!("RadProxy/", env!("CARGO_PKG_VERSION")),
        "rad-proxy",
        release_repo(),
    )
}

/// Checks for a newer `RadProxy` release and returns detailed status (`UpToDate`, `Building`, or `Staged`).
pub fn check_and_stage_detailed() -> Result<rad_core::auto_update::UpdateCheckOutcome, String> {
    rad_core::auto_update::check_and_stage_launcher_update_detailed(
        env!("CARGO_PKG_VERSION"),
        concat!("RadProxy/", env!("CARGO_PKG_VERSION")),
        "rad-proxy",
        release_repo(),
    )
}

/// Spawns a background watcher that checks for updates at the configured interval while running.
pub fn spawn_background_watcher(
    cfg_path: std::path::PathBuf,
    on_radon_updated: Option<Box<dyn Fn() + Send>>,
) {
    spawn_launcher_update_watcher(
        cfg_path,
        env!("CARGO_PKG_VERSION"),
        concat!("RadProxy/", env!("CARGO_PKG_VERSION")),
        "rad-proxy",
        release_repo(),
        "update downloaded in background; type 'update' to restart and apply",
        on_radon_updated,
    );
}
