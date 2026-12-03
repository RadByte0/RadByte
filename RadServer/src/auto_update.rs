//! Automatic startup updater for `RadServer`, version modules, and `RadAPI` runtimes.

use std::path::Path;
use std::time::Duration;

use rad_core::api_runtime::{api_library_filename, api_release_asset_name, api_target_info};
use rad_core::auto_update::{
    apply_staged_binary_and_restart, check_and_update_radons, cleanup_old_binary,
    cleanup_stale_staged_update, fetch_latest_release_tag, format_newer_version_notice,
    is_auto_update_enabled, is_auto_update_launcher_enabled, is_auto_update_radapi_enabled,
    is_auto_update_radons_enabled, is_auto_update_versions_enabled, spawn_launcher_update_watcher,
    stage_binary_update_from_reader, stream_reader_to_file,
};

fn release_repo() -> &'static str {
    option_env!("RADBYTE_RELEASE_REPOSITORY").unwrap_or("RadByte0/RadByte")
}

/// Checks GitHub Releases for newer launcher, version library, and `RadAPI` updates when enabled.
pub fn run_startup_auto_update(cfg_path: &Path, work_dir: &Path, versions_dir: &Path) {
    cleanup_old_binary();
    cleanup_stale_staged_update(env!("CARGO_PKG_VERSION"));
    let repo = release_repo();
    if !is_auto_update_enabled(cfg_path) {
        return;
    }
    let Ok((target, _, lib_ext)) = api_target_info() else {
        return;
    };
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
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
        format_newer_version_notice("RadServer", env!("CARGO_PKG_VERSION"), &latest_tag, repo)
    {
        tracing::warn!("{msg}");
        true
    } else {
        false
    };
    let dl_client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| client.clone());

    if is_auto_update_launcher_enabled(cfg_path) && has_newer {
        let asset = format!("rad-server-{target}{exe_ext}");
        let url = format!("https://github.com/{repo}/releases/download/{latest_tag}/{asset}");
        match dl_client
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
        {
            Ok(resp) => {
                if let Err(e) =
                    stage_binary_update_from_reader(resp, 64 * 1024 * 1024, Some(&latest_tag))
                {
                    tracing::warn!(error = %e, "RadServer update download failed");
                } else {
                    tracing::info!(tag = %latest_tag, "auto-updated RadServer; restarting");
                    if let Err(e) = apply_staged_binary_and_restart() {
                        tracing::warn!(error = %e, "RadServer self-update failed");
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, %url, "failed to download RadServer update");
            }
        }
    }

    // Update installed version library (`versions/<version>/`) if it came from an older release tag.
    let active_ver = crate::version_selection::read_configured_version(cfg_path)
        .unwrap_or_else(|| "26.3".to_owned());
    let ver_dir = versions_dir.join(&active_ver);
    let manifest_path = ver_dir.join("version.json");
    let tag_marker = ver_dir.join(".release_tag");
    let current_ver_tag = std::fs::read_to_string(&tag_marker).unwrap_or_default();
    if is_auto_update_versions_enabled(cfg_path)
        && manifest_path.is_file()
        && current_ver_tag.trim() != latest_tag
        && let Ok(raw) = std::fs::read_to_string(&manifest_path)
        && let Ok(mut json) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        let asset = format!("rad-version-{active_ver}-{target}.{lib_ext}");
        let url = format!("https://github.com/{repo}/releases/download/{latest_tag}/{asset}");
        if let Ok(resp) = dl_client
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
        {
            let lib_path = ver_dir.join(&asset);
            if let Ok((size_bytes, sha256)) =
                stream_reader_to_file(resp, &lib_path, 64 * 1024 * 1024, false)
            {
                json["library"]["path"] = serde_json::Value::String(asset);
                json["library"]["size_bytes"] = serde_json::Value::from(size_bytes);
                json["library"]["sha256"] = serde_json::Value::String(sha256);
                if let Ok(updated) = serde_json::to_string_pretty(&json) {
                    let _ = std::fs::write(&manifest_path, updated);
                    let _ = std::fs::write(&tag_marker, &latest_tag);
                    tracing::info!(version = %active_ver, tag = %latest_tag, "auto-updated version library");
                }
            }
        }
    }

    // Update installed RadAPI runtime (`apis/v1/`) if present.
    let api_dir = work_dir.join("apis").join("v1");
    let api_tag_marker = api_dir.join(".release_tag");
    let current_api_tag = std::fs::read_to_string(&api_tag_marker).unwrap_or_default();
    if is_auto_update_radapi_enabled(cfg_path)
        && api_dir.is_dir()
        && current_api_tag.trim() != latest_tag
        && let (Ok(asset), Ok(local_name)) = (api_release_asset_name(1), api_library_filename(1))
    {
        let url = format!("https://github.com/{repo}/releases/download/{latest_tag}/{asset}");
        if let Ok(resp) = dl_client
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
        {
            let dest = api_dir.join(local_name);
            if stream_reader_to_file(resp, &dest, 32 * 1024 * 1024, false).is_ok() {
                let _ = std::fs::write(&api_tag_marker, &latest_tag);
                tracing::info!(tag = %latest_tag, "auto-updated RadAPI v1 runtime");
            }
        }
    }

    if is_auto_update_radons_enabled(cfg_path) {
        check_and_update_radons(&client, &dl_client, &work_dir.join("radons"));
    }
}

/// Spawns a background watcher that checks for updates at the configured interval while running.
pub fn spawn_background_watcher(cfg_path: std::path::PathBuf) {
    if !is_auto_update_enabled(&cfg_path) {
        let repo = release_repo();
        std::thread::spawn(move || {
            let Ok(client) = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(5))
                .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
                .build()
            else {
                return;
            };
            if let Ok(latest_tag) = fetch_latest_release_tag(&client, repo)
                && let Some(msg) = format_newer_version_notice(
                    "RadServer",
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
    spawn_launcher_update_watcher(
        cfg_path,
        env!("CARGO_PKG_VERSION"),
        concat!("RadServer/", env!("CARGO_PKG_VERSION")),
        "rad-server",
        release_repo(),
        "update downloaded in background; type 'update' to save world and restart",
        None,
    );
}

/// Computes exponential backoff clamped to `5s..=15s` for polling GitHub Release assets.
#[allow(dead_code)]
#[must_use]
pub fn poll_backoff_duration(attempt: u32) -> Duration {
    let secs = 5u64.saturating_mul(1u64 << attempt.min(2)).min(15);
    Duration::from_secs(secs)
}

/// Atomically replaces `current` with `staged_tmp` via rename-aside (`current` -> `current.old`).
#[allow(dead_code)]
pub fn atomic_rename_aside_replace(current: &Path, staged_tmp: &Path) -> std::io::Result<()> {
    let meta = std::fs::metadata(staged_tmp)?;
    if meta.len() == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "staged update file is empty",
        ));
    }
    if current.exists() {
        let old_path = current.with_extension("old");
        let _ = std::fs::remove_file(&old_path);
        std::fs::rename(current, &old_path)?;
    }
    std::fs::rename(staged_tmp, current)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(current, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_backoff_retries_404_until_ready() {
        assert_eq!(poll_backoff_duration(0), Duration::from_secs(5));
        assert_eq!(poll_backoff_duration(1), Duration::from_secs(10));
        assert_eq!(poll_backoff_duration(2), Duration::from_secs(15));
        assert_eq!(poll_backoff_duration(10), Duration::from_secs(15));
    }

    #[test]
    fn atomic_rename_aside_replaces_binary_cleanly() {
        let dir = std::env::temp_dir().join(format!("radserver-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let current = dir.join("rad-server");
        let tmp = dir.join("rad-server.tmp");
        std::fs::write(&current, b"old-bin").unwrap();
        std::fs::write(&tmp, b"new-bin").unwrap();

        atomic_rename_aside_replace(&current, &tmp).expect("atomic replace");
        assert_eq!(std::fs::read(&current).unwrap(), b"new-bin");
        assert_eq!(
            std::fs::read(current.with_extension("old")).unwrap(),
            b"old-bin"
        );
        assert!(!tmp.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
