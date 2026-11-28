//! Automatic startup updater for `RadServer`, version modules, and `RadAPI` runtimes.

use std::path::Path;
use std::time::Duration;

use rad_core::api_runtime::{api_library_filename, api_release_asset_name, api_target_info};
use rad_core::auto_update::{
    apply_staged_binary_and_restart, cleanup_old_binary, cleanup_stale_staged_update,
    extract_tag_from_release_url, format_newer_version_notice, get_auto_update_interval_minutes,
    has_staged_binary_update, is_auto_update_enabled, is_auto_update_launcher_enabled,
    is_auto_update_radapi_enabled, is_auto_update_radons_enabled, is_auto_update_versions_enabled,
    is_newer_version, scan_radon_github_targets, stage_binary_update_from_reader,
    staged_binary_update_tag, stream_reader_to_file, update_radon_manifest_version,
};

fn release_repo() -> &'static str {
    option_env!("RADBYTE_RELEASE_REPOSITORY").unwrap_or("RadByte0/RadByte")
}

fn fetch_latest_tag(client: &reqwest::blocking::Client, repo: &str) -> Result<String, String> {
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let api_err = match client
        .get(&api_url)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<serde_json::Value>())
    {
        Ok(rel) => {
            if let Some(tag) = rel["tag_name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(tag.to_owned());
            }
            "missing tag_name in GitHub API response".to_owned()
        }
        Err(e) => e.to_string(),
    };

    let web_url = format!("https://github.com/{repo}/releases/latest");
    match client
        .get(&web_url)
        .send()
        .and_then(|r| r.error_for_status())
    {
        Ok(resp) => {
            if let Some(tag) = extract_tag_from_release_url(resp.url().as_str()) {
                return Ok(tag);
            }
            Err(format!(
                "GitHub API failed ({api_err}); release URL did not resolve to a tag: {}",
                resp.url()
            ))
        }
        Err(e) => Err(format!(
            "GitHub API failed ({api_err}); web fallback failed ({e})"
        )),
    }
}

/// Checks GitHub Releases for newer launcher, version library, and `RadAPI` updates when enabled.
pub fn run_startup_auto_update(cfg_path: &Path, work_dir: &Path, versions_dir: &Path) {
    cleanup_old_binary();
    cleanup_stale_staged_update(env!("CARGO_PKG_VERSION"));
    let repo = release_repo();
    if !is_auto_update_enabled(cfg_path) {
        std::thread::spawn(move || {
            let Ok(client) = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(5))
                .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
                .build()
            else {
                return;
            };
            if let Ok(latest_tag) = fetch_latest_tag(&client, repo)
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

    let latest_tag = match fetch_latest_tag(&client, repo) {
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
        check_radon_updates(&client, &dl_client, &work_dir.join("radons"));
    }
}

fn check_radon_updates(
    api_client: &reqwest::blocking::Client,
    dl_client: &reqwest::blocking::Client,
    radons_dir: &Path,
) {
    for target in scan_radon_github_targets(radons_dir) {
        if let Ok(latest_tag) = fetch_latest_tag(api_client, &target.repo)
            && is_newer_version(&latest_tag, &target.version)
        {
            let asset_name = format!("{}.wasm", target.id);
            let url = format!(
                "https://github.com/{}/releases/download/{latest_tag}/{asset_name}",
                target.repo
            );
            let wasm_dest = target
                .manifest_path
                .parent()
                .unwrap_or(radons_dir)
                .join(&asset_name);
            if let Ok(resp) = dl_client
                .get(&url)
                .send()
                .and_then(|r| r.error_for_status())
                && stream_reader_to_file(resp, &wasm_dest, 32 * 1024 * 1024, false).is_ok()
                && update_radon_manifest_version(&target.manifest_path, &latest_tag).is_ok()
            {
                tracing::info!(
                    radon = %target.id,
                    current = %target.version,
                    latest = %latest_tag,
                    repo = %target.repo,
                    "auto-updated Radon from GitHub"
                );
            } else {
                tracing::info!(
                    radon = %target.id,
                    current = %target.version,
                    latest = %latest_tag,
                    repo = %target.repo,
                    "newer Radon release available on GitHub"
                );
            }
        }
    }
}

/// Downloads and stages a newer `RadServer` binary in the background while the server is running.
pub fn check_and_stage_in_background() -> Result<Option<String>, String> {
    let api_client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let dl_client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| api_client.clone());
    check_and_stage_with_client(&api_client, &dl_client)
}

fn check_and_stage_with_client(
    api_client: &reqwest::blocking::Client,
    dl_client: &reqwest::blocking::Client,
) -> Result<Option<String>, String> {
    let (target, _, _) = api_target_info().map_err(|e| e.to_string())?;
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    let repo = release_repo();
    let latest_tag = fetch_latest_tag(api_client, repo)?;
    if !is_newer_version(&latest_tag, env!("CARGO_PKG_VERSION")) {
        cleanup_stale_staged_update(env!("CARGO_PKG_VERSION"));
        return Ok(None);
    }
    let need_download = !has_staged_binary_update()
        || staged_binary_update_tag().is_none_or(|staged| is_newer_version(&latest_tag, &staged));
    if need_download {
        let asset = format!("rad-server-{target}{exe_ext}");
        let url = format!("https://github.com/{repo}/releases/download/{latest_tag}/{asset}");
        let resp = dl_client
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("failed to download {url}: {e}"))?;
        stage_binary_update_from_reader(resp, 64 * 1024 * 1024, Some(&latest_tag))?;
    }
    Ok(Some(latest_tag))
}

/// Spawns a background watcher that checks for updates at the configured interval while running.
pub fn spawn_background_watcher(cfg_path: std::path::PathBuf) {
    if !is_auto_update_enabled(&cfg_path) {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(60));
        let Ok(api_client) = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
            .build()
        else {
            return;
        };
        let dl_client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| api_client.clone());
        let radons_dir = cfg_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("radons");
        let mut last_notified_tag: Option<String> = None;
        loop {
            if !is_auto_update_enabled(&cfg_path) {
                return;
            }
            if is_auto_update_radons_enabled(&cfg_path) {
                check_radon_updates(&api_client, &dl_client, &radons_dir);
            }
            if is_auto_update_launcher_enabled(&cfg_path) {
                match check_and_stage_with_client(&api_client, &dl_client) {
                    Ok(Some(tag)) => {
                        if last_notified_tag.as_deref() != Some(tag.as_str()) {
                            tracing::info!(
                                tag = %tag,
                                "update downloaded in background; type 'update' to save world and restart"
                            );
                            last_notified_tag = Some(tag);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::debug!(error = %e, "background update check failed");
                    }
                }
            }
            let mins = get_auto_update_interval_minutes(&cfg_path);
            std::thread::sleep(Duration::from_secs(mins.saturating_mul(60)));
        }
    });
}
