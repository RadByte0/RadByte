//! Automatic startup updater for `RadServer`, version modules, and `RadAPI` runtimes.

use std::path::Path;
use std::time::Duration;

use rad_core::api_runtime::{api_library_filename, api_release_asset_name, api_target_info};
use rad_core::app::auto_update::is_auto_update_radons_enabled;
use rad_core::auto_update::{
    apply_staged_binary_and_restart, check_and_update_radons, cleanup_old_binary,
    cleanup_stale_staged_update, fetch_latest_release_tag, format_newer_version_notice,
    is_auto_update_enabled, is_auto_update_launcher_enabled, is_auto_update_radapi_enabled,
    is_auto_update_versions_enabled, spawn_launcher_update_watcher,
};
use rad_core::version_package::LoadedVersionPackage;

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
                match stage_binary_update_from_reader(resp, 64 * 1024 * 1024, Some(&latest_tag)) {
                    Err(e) => {
                        tracing::warn!(error = %e, "RadServer update download failed");
                    }
                    Ok(staged) => match verify_staged_binary_checksum(&dl_client, &url, &staged) {
                        Ok(()) => {
                            // Re-verify at apply time (§1.4) before applying.
                            match verify_pre_staged_update(
                                concat!("RadServer/", env!("CARGO_PKG_VERSION")),
                                "rad-server",
                                repo,
                            ) {
                                Ok(()) => {
                                    tracing::info!(tag = %latest_tag, "auto-updated RadServer; restarting");
                                    if let Err(e) = apply_staged_binary_and_restart() {
                                        tracing::warn!(error = %e, "RadServer self-update failed");
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e, "RadServer apply-time verification failed; not applying")
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "RadServer update checksum verification failed; not applying")
                        }
                    },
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
        // §4.3 anti-downgrade: strictly newer tags only (a missing
        // marker counts as unknown and may update to a parsable latest).
        && should_update_to_tag(current_ver_tag.trim(), latest_tag.trim())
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
            let content_length = resp
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let lib_path = ver_dir.join(&asset);
            // §1.3: download to a staging file, verify against the
            // release sidecar, and only then rename into place. The
            // manifest hash below is taken from the verified staged
            // file (before the rename), never self-pinned from an
            // unverified download written straight to `lib_path`.
            let staging = lib_path.with_extension("download");
            match stream_reader_to_file(resp, &staging, 64 * 1024 * 1024, false) {
                Ok((size_bytes, sha256)) => {
                    if content_length.is_some_and(|expected| expected != size_bytes) {
                        let _ = std::fs::remove_file(&staging);
                        tracing::warn!(
                            version = %active_ver, tag = %latest_tag,
                            expected = ?content_length, got = size_bytes,
                            "version library size mismatch; keeping previous library"
                        );
                    } else {
                        match verify_staged_binary_checksum(&dl_client, &url, &staging) {
                            Ok(()) => match std::fs::rename(&staging, &lib_path) {
                                Ok(()) => {
                                    json["library"]["path"] = serde_json::Value::String(asset);
                                    json["library"]["size_bytes"] =
                                        serde_json::Value::from(size_bytes);
                                    json["library"]["sha256"] = serde_json::Value::String(sha256);
                                    if let Ok(updated) = serde_json::to_string_pretty(&json) {
                                        let _ = std::fs::write(&manifest_path, updated);
                                        let _ = std::fs::write(&tag_marker, &latest_tag);
                                        tracing::info!(version = %active_ver, tag = %latest_tag, "auto-updated version library");
                                    }
                                }
                                Err(e) => {
                                    let _ = std::fs::remove_file(&staging);
                                    tracing::warn!(error = %e, "failed to install verified version library");
                                }
                            },
                            Err(e) => {
                                tracing::warn!(error = %e, "version library checksum verification failed; keeping previous library");
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "version library download failed; keeping previous library");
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
            // §1.3, mirroring RadProxy: stage, verify, then rename —
            // a checksum failure leaves the previous runtime untouched.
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

use rad_core::auto_update::{
    should_update_to_tag, stage_binary_update_from_reader, stream_reader_to_file,
    verify_pre_staged_update, verify_staged_binary_checksum,
};

/// Download to a file with SHA256 verification
fn download_stream_to_file<R: std::io::Read>(
    mut reader: R,
    dest: &Path,
    max_bytes: usize,
    _set_executable: bool,
) -> Result<(u64, String), String> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    // Create temp file with .tmp.{pid} extension
    let mut tmp_os = dest.as_os_str().to_owned();
    tmp_os.push(format!(".tmp.{}", std::process::id()));
    let tmp_path = std::path::PathBuf::from(tmp_os);

    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }

    let file = std::fs::File::create(&tmp_path)
        .map_err(|e| format!("Failed to create temporary update file: {e}"))?;
    let mut writer = std::io::BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0usize;

    loop {
        let read = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(format!("Failed reading update payload: {e}"));
            }
        };
        if read == 0 {
            break;
        }
        total = total.saturating_add(read);
        if total > max_bytes {
            let _ = std::fs::remove_file(&tmp_path);
            return Err("Invalid update payload size".into());
        }
        hasher.update(&buf[..read]);
        if let Err(e) = writer.write_all(&buf[..read]) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("Failed writing staged update: {e}"));
        }
    }
    if total == 0 {
        let _ = std::fs::remove_file(&tmp_path);
        return Err("Empty update payload".into());
    }
    if let Err(e) = writer.flush() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Failed flushing staged update: {e}"));
    }
    drop(writer);

    #[cfg(unix)]
    if _set_executable {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755));
    }

    if let Err(e) = std::fs::rename(&tmp_path, dest) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Failed to finalize staged update: {e}"));
    }

    let sha256 = hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut acc, b| {
            use std::fmt::Write;
            let _ = write!(acc, "{b:02x}");
            acc
        });
    Ok((total as u64, sha256))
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
#[must_use]
pub fn poll_backoff_duration(attempt: u32) -> Duration {
    let secs = 5u64.saturating_mul(1u64 << attempt.min(2)).min(15);
    Duration::from_secs(secs)
}

/// Atomically replaces `current` with `staged_tmp` via rename-aside (`current` -> `current.old`).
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

/// Pure anti-downgrade gate for manual staging: only a strictly newer
/// latest tag proceeds (delegates to RadCore's `should_update_to_tag`).
fn should_stage_manual_update(current_tag: &str, latest_tag: &str) -> bool {
    should_update_to_tag(current_tag, latest_tag)
}

/// Download both the `rad-server` binary and the version library for a manual update during `rs update`.
/// Returns `Ok(true)` if both files were downloaded successfully and staged, ready for restart.
/// Returns `Ok(false)` if no update was available or if waiting for assets to be published.
pub fn stage_version_library_update(
    _cfg_path: &Path,
    _work_dir: &Path,
    versions_dir: &Path,
    version_manifest: &LoadedVersionPackage,
) -> Result<bool, String> {
    let Ok((target, _, lib_ext)) = api_target_info() else {
        return Err("unsupported platform for update".into());
    };
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };

    let repo = release_repo();

    // Create HTTP clients
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("failed to create HTTP client: {e}"))?;

    let dl_client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("RadServer/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("failed to create download client: {e}"))?;

    let latest_tag = fetch_latest_release_tag(&client, repo)
        .map_err(|e| format!("failed to fetch latest release tag: {e}"))?;

    // §4.3 anti-downgrade gate: stage only when the latest tag is
    // strictly newer than the installed version library's recorded
    // release tag (a missing marker counts as unknown and may update
    // to a parsable latest, mirroring the startup path).
    let ver_dir = versions_dir.join(&version_manifest.manifest().game_version);
    let current_ver_tag = std::fs::read_to_string(ver_dir.join(".release_tag")).unwrap_or_default();
    if !should_stage_manual_update(current_ver_tag.trim(), latest_tag.trim()) {
        tracing::info!(
            current = %current_ver_tag.trim(),
            tag = %latest_tag,
            "manual update is not newer than the installed version library; skipping staging"
        );
        return Ok(false);
    }

    tracing::info!(tag = %latest_tag, "downloading update binaries with backoff polling");

    // Download rad-server binary with backoff polling
    let exe_asset = format!("rad-server-{target}{exe_ext}");
    download_binary_with_backoff(&dl_client, &latest_tag, &exe_asset, 64 * 1024 * 1024)?;

    // Download version library with backoff polling
    let ver_asset = format!(
        "rad-version-{}-{target}.{lib_ext}",
        version_manifest.manifest().game_version
    );
    let ver_lib_path = ver_dir.join(&ver_asset);
    let lib_meta = version_manifest.manifest().library.as_ref();

    if let Some(lib) = lib_meta {
        // The local manifest pin describes the *old* installed file,
        // so it can never verify the *new* download (that would pin
        // the update to the previous version). It is used only as a
        // warning signal here: the downloaded file is verified
        // against the NEW release's `.sha256` sidecar inside
        // `download_library_with_backoff`. (Local-file verification
        // elsewhere still uses the pin, unchanged.)
        if lib.sha256.is_empty() {
            tracing::warn!(
                asset = %ver_asset,
                "no pinned SHA256 in local manifest; relying on mandatory sidecar verification for downloaded library"
            );
        }
        // Download, verify, and stage the library
        // Use Content-Length validation instead of comparing against old file size
        download_library_with_backoff(
            &dl_client,
            &latest_tag,
            &ver_asset,
            &ver_lib_path,
            64 * 1024 * 1024,
        )?;
    }

    // Both binaries are downloaded and verified
    tracing::info!(tag = %latest_tag, "update binaries downloaded successfully, staging for restart");
    Ok(true)
}

/// Downloads the rad-server executable with backoff on 404 or other failures.
fn download_binary_with_backoff(
    client: &reqwest::blocking::Client,
    tag: &str,
    asset: &str,
    max_bytes: usize,
) -> Result<(), String> {
    let url = format!(
        "https://github.com/{}/releases/download/{}/{}",
        release_repo(),
        tag,
        asset
    );

    let mut attempts: u32 = 0;

    loop {
        match client.get(&url).send().and_then(|r| r.error_for_status()) {
            Ok(resp) => {
                // Use stage_binary_update_from_reader which creates exe.new,
                // then verify against the .sha256 sidecar before returning.
                let staged = stage_binary_update_from_reader(resp, max_bytes, Some(tag))?;
                verify_staged_binary_checksum(client, &url, &staged)?;
                return Ok(());
            }
            Err(e) => {
                tracing::debug!(error = %e, attempt = attempts, "binary not ready yet");
            }
        }

        attempts += 1;
        if attempts > 30 {
            return Err(format!(
                "timed out waiting for {} after {} attempts",
                asset, attempts
            ));
        }

        let delay = poll_backoff_duration(attempts.saturating_sub(1));
        std::thread::sleep(delay);
    }
}

/// Downloads and verifies a version library with backoff retrying.
/// Uses HTTP Content-Length header validation instead of comparing against old file size.
/// The downloaded file is verified against the NEW release's
/// `.sha256` sidecar — never against the old local manifest pin,
/// which describes the previously installed file.
fn download_library_with_backoff(
    client: &reqwest::blocking::Client,
    tag: &str,
    asset: &str,
    final_path: &Path,
    max_bytes: usize,
) -> Result<(), String> {
    let url = format!(
        "https://github.com/{}/releases/download/{tag}/{asset}",
        release_repo()
    );
    let mut attempts: u32 = 0;

    loop {
        match client.get(&url).send().and_then(|r| r.error_for_status()) {
            Ok(resp) => {
                // Get expected size from Content-Length header (authoritative source)
                let content_length = resp
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());

                let expected_size = match content_length {
                    Some(len) => len,
                    None => {
                        tracing::warn!(
                            asset = %asset,
                            "missing Content-Length header"
                        );
                        return Err(format!("missing Content-Length header for {}", asset));
                    }
                };

                // Stream to temp file first
                let mut tmp_os = final_path.as_os_str().to_owned();
                tmp_os.push(".tmp");
                let tmp_path = std::path::PathBuf::from(tmp_os);

                if let Ok((size, _sha)) = download_stream_to_file(resp, &tmp_path, max_bytes, false)
                {
                    // Validate downloaded size against HTTP Content-Length
                    if size != expected_size {
                        tracing::warn!(
                            asset = %asset,
                            expected_content_length = expected_size,
                            got_size = size,
                            "version library size mismatch with Content-Length, retrying"
                        );
                        let _ = std::fs::remove_file(&tmp_path);
                        attempts += 1;
                        if attempts > 30 {
                            return Err(format!(
                                "timed out waiting for {} after {} attempts",
                                asset, attempts
                            ));
                        }
                        std::thread::sleep(poll_backoff_duration(attempts.saturating_sub(1)));
                        continue;
                    }

                    // Mandatory sidecar verification of the staged download
                    // against the NEW release sidecar (see fn docs): the
                    // old local-manifest pin is intentionally not compared
                    // here, as it describes the previously installed file.
                    // (§1.3/§1.4): missing/unparsable sidecar or a mismatch
                    // discards the staged file (inside the verifier) and is
                    // retried like the other validation failures above.
                    if let Err(e) = verify_staged_binary_checksum(client, &url, &tmp_path) {
                        tracing::warn!(
                            error = %e,
                            asset = %asset,
                            "version library sidecar verification failed, retrying"
                        );
                        let _ = std::fs::remove_file(&tmp_path);
                        attempts += 1;
                        if attempts > 30 {
                            return Err(format!(
                                "timed out waiting for {} after {} attempts",
                                asset, attempts
                            ));
                        }
                        std::thread::sleep(poll_backoff_duration(attempts.saturating_sub(1)));
                        continue;
                    }

                    // Verify magic header from only the first 4 bytes.
                    // `<4`-byte (or unreadable/invalid) files are a clean
                    // retryable failure — previously a failed `read_exact`
                    // silently fell through and installed the short file.
                    if let Err(e) = rad_core::auto_update::validate_file_magic_header(&tmp_path) {
                        tracing::warn!(
                            error = %e,
                            asset = %asset,
                            "downloaded file has invalid magic header for this platform, retrying"
                        );
                        let _ = std::fs::remove_file(&tmp_path);
                        attempts += 1;
                        if attempts > 30 {
                            return Err(format!(
                                "timed out waiting for {} after {} attempts",
                                asset, attempts
                            ));
                        }
                        std::thread::sleep(poll_backoff_duration(attempts.saturating_sub(1)));
                        continue;
                    }

                    // Atomically move to final location
                    atomic_rename_aside_replace(final_path, &tmp_path)
                        .map_err(|e| e.to_string())?;
                    tracing::info!(
                        asset = %asset,
                        size = expected_size,
                        "version library downloaded and verified against Content-Length"
                    );
                    return Ok(());
                } else {
                    tracing::debug!(asset = %asset, "download stream failed");
                }
            }
            Err(e) => {
                tracing::debug!(error = %e, attempt = attempts, "version library not ready yet");
            }
        }

        attempts += 1;
        if attempts > 30 {
            return Err(format!(
                "timed out waiting for {} after {} attempts",
                asset, attempts
            ));
        }

        let delay = poll_backoff_duration(attempts.saturating_sub(1));
        std::thread::sleep(delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_gate_rejects_downgrade_for_version_and_radapi_updates() {
        // §4.3: version DLL and RadAPI triggers use the strict gate.
        assert!(should_update_to_tag("v0.7.18", "v0.7.20"));
        assert!(!should_update_to_tag("v0.7.20", "v0.7.18"));
        assert!(!should_update_to_tag("v0.7.20", "v0.7.20"));
        assert!(should_update_to_tag("", "v0.7.20")); // no marker yet
        assert!(!should_update_to_tag("", "nightly")); // unparsable latest
    }

    #[test]
    fn manual_stage_gate_rejects_downgrade_and_equal() {
        // Gate used by `stage_version_library_update` itself.
        assert!(should_stage_manual_update("v0.7.18", "v0.7.20"));
        assert!(!should_stage_manual_update("v0.7.20", "v0.7.18")); // downgrade
        assert!(!should_stage_manual_update("v0.7.20", "v0.7.20")); // equal
        assert!(!should_stage_manual_update("v0.7.20", "nightly")); // unparsable
        assert!(should_stage_manual_update("", "v0.7.20")); // no marker yet
        assert!(!should_stage_manual_update("", "nightly"));
    }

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
