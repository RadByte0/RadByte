//! Cross-platform auto-update helpers for RadByte launchers and version modules.

use std::ffi::OsStr;
use std::path::Path;

/// Validate downloaded binary/library magic header for the current platform.
///
/// WebAssembly (`\0asm`) is accepted on every platform: Radon `.wasm`
/// payloads are staged through the same `stream_reader_to_file` helper
/// as native binaries, and accepting the Wasm magic here is harmless
/// for native staging because checksum verification always follows.
pub fn validate_magic_header(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    // WebAssembly: "\0asm" (accepted on all platforms, see above).
    if &bytes[0..4] == b"\0asm" {
        return true;
    }
    // Windows PE: "MZ"
    if cfg!(windows) && bytes[0] == b'M' && bytes[1] == b'Z' {
        return true;
    }
    // Linux ELF: "\x7fELF"
    if cfg!(target_os = "linux") && bytes[0] == 0x7f && &bytes[1..4] == b"ELF" {
        return true;
    }
    // macOS Mach-O: various magic numbers
    if cfg!(target_os = "macos") {
        let magic = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        // MH_MAGIC, MH_CIGAM, MH_MAGIC_64, MH_CIGAM_64, FAT_MAGIC, FAT_CIGAM
        if matches!(
            magic,
            0xFEEDFACE | 0xCEFAEDFE | 0xFEEDFACF | 0xCFFAEDFE | 0xCAFEBABE | 0xBEBAFECA
        ) {
            return true;
        }
    }
    false
}

/// Validates only the first 4 bytes of the file at `path` against
/// [`validate_magic_header`], without reading the whole staged file
/// into RAM. Files shorter than 4 bytes are a clean `Err` (never a
/// panic), as are unreadable files and invalid magic.
pub fn validate_file_magic_header(path: &Path) -> Result<(), String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("open staged update for magic check: {e}"))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).map_err(|e| {
        format!("staged update too small or unreadable for magic check (<4 bytes): {e}")
    })?;
    if !validate_magic_header(&magic) {
        return Err("staged update binary has invalid magic header for this platform".to_owned());
    }
    Ok(())
}

/// Returns `true` if `raw` is a console update command (`"update"` or `"<launcher_prefix> update"`).
#[must_use]
pub fn is_console_update_command(raw: &str, launcher_prefix: &str) -> bool {
    let trimmed = raw.trim().trim_start_matches('/');
    let mut parts = trimmed.split_ascii_whitespace();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(a), None, None) => a.eq_ignore_ascii_case("update"),
        (Some(a), Some(b), None) => {
            a.eq_ignore_ascii_case(launcher_prefix) && b.eq_ignore_ascii_case("update")
        }
        _ => false,
    }
}

/// Parses a tag like `"v0.3.5"` or `"0.3.5"` into `(major, minor, patch)`.
#[must_use]
pub fn parse_semver(tag: &str) -> Option<(u64, u64, u64)> {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

/// Returns `true` when `latest_tag` is strictly newer than `current_version`.
#[must_use]
pub fn is_newer_version(latest_tag: &str, current_version: &str) -> bool {
    match (parse_semver(latest_tag), parse_semver(current_version)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

/// Returns `true` when a component update to `latest_tag` should proceed.
///
/// Anti-downgrade gate (§4.3): only a strictly newer SemVer proceeds.
/// If `latest_tag` does not parse, no update ever proceeds. If the
/// *current* tag is empty or unparsable (e.g. no `.release_tag` marker
/// yet, a first install), an update is allowed as long as `latest_tag`
/// parses, since there is no known version to downgrade from.
#[must_use]
pub fn should_update_to_tag(current_tag: &str, latest_tag: &str) -> bool {
    if parse_semver(latest_tag).is_none() {
        return false;
    }
    if parse_semver(current_tag).is_none() {
        return true;
    }
    is_newer_version(latest_tag, current_tag)
}

/// Returns `true` when a recorded staged-update tag is strictly newer
/// than `current_version` (anti-downgrade gate for applying a
/// pre-staged binary; equal or older tags, and unparsable tags, refuse).
#[must_use]
pub fn staged_tag_is_newer(staged_tag: &str, current_version: &str) -> bool {
    is_newer_version(staged_tag, current_version)
}

/// Returns `true` when `id` is safe to use as a file-name stem
/// (`^[A-Za-z0-9_-]+$`, §4.4). Rejects path traversal such as
/// `../../x` before any path is built from a Radon `id`.
#[must_use]
pub fn is_valid_radon_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Extracts the release tag from a resolved GitHub release URL (`/releases/tag/<tag>`).
#[must_use]
pub fn extract_tag_from_release_url(url: &str) -> Option<String> {
    let (_, after) = url.split_once("/releases/tag/")?;
    let tag = after.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        return None;
    }
    Some(tag.to_owned())
}

/// Returns a console notice string when `latest_tag` is newer than `current_version`.
#[must_use]
pub fn format_newer_version_notice(
    app_name: &str,
    current_version: &str,
    latest_tag: &str,
    repo: &str,
) -> Option<String> {
    if !is_newer_version(latest_tag, current_version) {
        return None;
    }
    let clean_current = current_version.trim_start_matches(['v', 'V']);
    let clean_latest = latest_tag.trim_start_matches(['v', 'V']);
    Some(format!(
        "New {app_name} version available: v{clean_latest} (current: v{clean_current}) — https://github.com/{repo}/releases/tag/{latest_tag}"
    ))
}

fn is_truthy(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn is_falsy(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Returns `(rust_target, library_prefix, shared_ext)` for the current OS and architecture.
///
/// Rehomed here from the deleted `app::api_runtime` module (Stage 1b):
/// launchers and version-library downloads use it to build release
/// asset names. The RadAPI-specific helpers that lived alongside it
/// (`api_library_filename`, `api_release_asset_name`,
/// `resolve_api_library_path`, `has_radons_in_dir`) were removed with
/// the RadAPI download/install logic.
pub fn target_info() -> Result<(&'static str, &'static str, &'static str), String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok(("x86_64-pc-windows-msvc", "", "dll")),
        ("windows", "aarch64") => Ok(("aarch64-pc-windows-msvc", "", "dll")),
        ("linux", "x86_64") if cfg!(target_env = "musl") => {
            Ok(("x86_64-unknown-linux-musl", "lib", "so"))
        }
        ("linux", "aarch64") if cfg!(target_env = "musl") => {
            Ok(("aarch64-unknown-linux-musl", "lib", "so"))
        }
        ("linux", "x86_64") => Ok(("x86_64-unknown-linux-gnu", "lib", "so")),
        ("linux", "aarch64") => Ok(("aarch64-unknown-linux-gnu", "lib", "so")),
        ("macos", "x86_64") => Ok(("x86_64-apple-darwin", "lib", "dylib")),
        ("macos", "aarch64") => Ok(("aarch64-apple-darwin", "lib", "dylib")),
        (os, arch) => Err(format!("Unsupported platform: {os}/{arch}")),
    }
}

/// Default background update check interval in minutes.
pub const DEFAULT_AUTO_UPDATE_INTERVAL_MINUTES: u64 = 30;
/// Minimum allowed background update check interval in minutes.
pub const MIN_AUTO_UPDATE_INTERVAL_MINUTES: u64 = 1;
/// Maximum allowed background update check interval in minutes (7 days).
pub const MAX_AUTO_UPDATE_INTERVAL_MINUTES: u64 = 10_080;
/// Default maximum online players allowed for automatic update restart (`0` = empty server only).
pub const DEFAULT_AUTO_UPDATE_MAX_PLAYERS: u64 = 0;
/// Default delay in seconds after detecting/staging an update before automatic restart.
pub const DEFAULT_AUTO_UPDATE_DELAY_SECS: u64 = 300;
/// Maximum configurable delay in seconds after detecting an update (24 hours).
pub const MAX_AUTO_UPDATE_DELAY_SECS: u64 = 86_400;

/// Granular auto-update configuration persisted in `rad.properties`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoUpdateSettings {
    /// Master toggle (`auto-update`).
    pub enabled: bool,
    /// Background check interval in minutes (`auto-update-interval-minutes`).
    pub interval_minutes: u64,
    /// Self-update launcher executable (`auto-update-launcher`).
    pub launcher: bool,
    /// Update installed Minecraft version module (`auto-update-versions`).
    pub versions: bool,
    /// Check Radons in `radons/` that declare a GitHub repo (`auto-update-radons`).
    pub radons: bool,
    /// Automatically stop, apply staged update, and restart (`auto-update-auto-restart`).
    pub auto_restart: bool,
    /// Maximum online players allowed before automatic update restart (`auto-update-max-players`).
    pub max_players: u64,
    /// Seconds to wait after staging an update before automatic restart (`auto-update-delay-secs`).
    pub delay_secs: u64,
}

impl Default for AutoUpdateSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_minutes: DEFAULT_AUTO_UPDATE_INTERVAL_MINUTES,
            launcher: true,
            versions: true,
            radons: true,
            auto_restart: true,
            max_players: DEFAULT_AUTO_UPDATE_MAX_PLAYERS,
            delay_secs: DEFAULT_AUTO_UPDATE_DELAY_SECS,
        }
    }
}

/// Radon manifest update target discovered in `radons/*.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadonUpdateTarget {
    /// Radon identifier (`id`).
    pub id: String,
    /// Currently installed Radon version (`version`).
    pub version: String,
    /// Normalized GitHub `"owner/repo"`.
    pub repo: String,
    /// Path to the radon `.toml` manifest on disk.
    pub manifest_path: std::path::PathBuf,
}

/// Normalizes `"owner/repo"` or `"https://github.com/owner/repo(.git)"` into `"owner/repo"`.
#[must_use]
pub fn parse_github_repo(raw: &str) -> Option<String> {
    let mut s = raw.trim().trim_end_matches('/');
    if let Some(rest) = s.strip_prefix("https://github.com/") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix("http://github.com/") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix("github.com/") {
        s = rest;
    }
    s = s.strip_suffix(".git").unwrap_or(s).trim_matches('/');
    let mut parts = s.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if owner.is_empty()
        || repo.is_empty()
        || parts.next().is_some()
        || !owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || !repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

/// Scans `radons_dir/*.toml` for Radons that declare `github` or `repository`.
#[must_use]
pub fn scan_radon_github_targets(radons_dir: &Path) -> Vec<RadonUpdateTarget> {
    let Ok(entries) = std::fs::read_dir(radons_dir) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut id = None;
        let mut version = None;
        let mut github = None;
        let mut repository = None;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let val = v
                .split('#')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
                .to_owned();
            if val.is_empty() {
                continue;
            }
            match k.trim() {
                "id" => id = Some(val),
                "version" => version = Some(val),
                "github" => github = Some(val),
                "repository" => repository = Some(val),
                _ => {}
            }
        }
        if let (Some(id), Some(version), Some(repo)) = (
            id,
            version,
            github
                .as_deref()
                .or(repository.as_deref())
                .and_then(parse_github_repo),
        ) {
            // §4.4: the `id` becomes a file name (`{id}.wasm`); reject
            // traversal ids (`../../x`) before any path is built from it.
            if !is_valid_radon_id(&id) {
                // `tracing` is only available with the `updater` feature,
                // which this (ungated) scan function must not require.
                #[cfg(feature = "updater")]
                tracing::warn!(
                    radon_id = %id,
                    manifest = %path.display(),
                    "rejecting Radon update target with unsafe id"
                );
                continue;
            }
            targets.push(RadonUpdateTarget {
                id,
                version,
                repo,
                manifest_path: path,
            });
        }
    }
    targets
}

fn read_property(cfg_path: &Path, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(cfg_path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            return Some(v.trim().to_owned());
        }
    }
    None
}

fn read_bool_property(cfg_path: &Path, key: &str, default: bool) -> bool {
    match read_property(cfg_path, key) {
        Some(v) if is_falsy(&v) => false,
        Some(v) if is_truthy(&v) => true,
        _ => default,
    }
}

const SECTION_GENERAL: &str = "# === General Auto-Update Settings (User-Editable) ===";
const SECTION_COMPONENTS: &str = "# === Components to Update (User-Editable) ===";
const SECTION_RESTART: &str = "# === Automatic Restart Policy (User-Editable) ===";
const SECTION_VERSION: &str = "# === Minecraft Version Selection (User-Editable) ===";
const SECTION_METADATA: &str = "# === Generated Version Metadata (Managed Automatically) ===";

fn section_for_rad_key(key: &str) -> Option<(&'static str, &'static str)> {
    match key.to_ascii_lowercase().as_str() {
        "auto-update" => Some((
            SECTION_GENERAL,
            "# Master toggle for background update checks (true | false)",
        )),
        "auto-update-interval-minutes" => Some((
            SECTION_GENERAL,
            "# Interval between background update checks in minutes (1..=10080)",
        )),
        "auto-update-launcher" => Some((
            SECTION_COMPONENTS,
            "# Self-update launcher executable (true | false)",
        )),
        "auto-update-versions" => Some((
            SECTION_COMPONENTS,
            "# Update Minecraft version packages (true | false)",
        )),
        "auto-update-radons" => Some((
            SECTION_COMPONENTS,
            "# Update Radons declaring a GitHub repo (true | false)",
        )),
        "auto-update-auto-restart" => Some((
            SECTION_RESTART,
            "# Automatically stop, apply staged update, and restart (true | false)",
        )),
        "auto-update-max-players" => Some((
            SECTION_RESTART,
            "# Maximum online players allowed for automatic restart (0 = empty only)",
        )),
        "auto-update-delay-secs" => Some((
            SECTION_RESTART,
            "# Delay in seconds after staging an update before restart (0..=86400)",
        )),
        "version" | "minecraft-version" => {
            Some((SECTION_VERSION, "# Target Minecraft version (e.g. 26.3)"))
        }
        "version-protocol" | "version-data-version" | "version-source" | "version-tag" => Some((
            SECTION_METADATA,
            "# Populated automatically when a version package is loaded",
        )),
        _ => None,
    }
}

fn find_pair_index(pairs: &[(&str, String)], raw_key: &str) -> Option<usize> {
    pairs.iter().position(|(pk, _)| {
        raw_key.eq_ignore_ascii_case(pk)
            || (*pk == "version" && raw_key.eq_ignore_ascii_case("minecraft-version"))
    })
}

fn insert_under_section(lines: &mut Vec<String>, section: &str, comment: &str, entry: String) {
    if let Some(sec_pos) = lines.iter().position(|l| l.trim() == section) {
        let mut insert_at = sec_pos + 1;
        while insert_at < lines.len() {
            let t = lines[insert_at].trim();
            if t.starts_with("# ===") {
                break;
            }
            if t.is_empty()
                && insert_at + 1 < lines.len()
                && lines[insert_at + 1].trim().starts_with("# ===")
            {
                break;
            }
            insert_at += 1;
        }
        lines.insert(insert_at, entry);
        lines.insert(insert_at, comment.to_owned());
        return;
    }

    // Section does not exist yet: insert user-editable sections before Generated Metadata if present.
    let insert_at = if section != SECTION_METADATA {
        lines
            .iter()
            .position(|l| l.trim() == SECTION_METADATA)
            .unwrap_or(lines.len())
    } else {
        lines.len()
    };
    let mut block = Vec::new();
    if insert_at > 0 && !lines[insert_at - 1].trim().is_empty() {
        block.push(String::new());
    }
    block.push(section.to_owned());
    block.push(comment.to_owned());
    block.push(entry);
    if insert_at < lines.len() && !lines[insert_at].trim().is_empty() {
        block.push(String::new());
    }
    lines.splice(insert_at..insert_at, block);
}

/// Upserts `pairs` into `cfg_path` (`rad.properties`), grouping new keys into commented
/// sections, normalizing `minecraft-version` to `version`, deduplicating updated keys,
/// and preserving existing user comments and unknown keys.
pub fn upsert_rad_properties(cfg_path: &Path, pairs: &[(&str, String)]) -> std::io::Result<()> {
    let existing = std::fs::read_to_string(cfg_path).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    let mut seen = vec![false; pairs.len()];

    if existing.trim().is_empty() {
        lines.push("# RadByte shared launcher and version configuration.".to_owned());
    } else {
        for line in existing.lines() {
            let trimmed = line.trim();
            if !trimmed.starts_with('#')
                && let Some((k, _)) = trimmed.split_once('=')
            {
                let key_trimmed = k.trim();
                if let Some(idx) = find_pair_index(pairs, key_trimmed) {
                    if !seen[idx] {
                        lines.push(format!("{}={}", pairs[idx].0, pairs[idx].1));
                        seen[idx] = true;
                    }
                    continue;
                }
            }
            lines.push(line.to_owned());
        }
    }

    for (idx, (k, v)) in pairs.iter().enumerate() {
        if seen[idx] {
            continue;
        }
        let entry = format!("{k}={v}");
        if let Some((section, comment)) = section_for_rad_key(k) {
            insert_under_section(&mut lines, section, comment, entry);
        } else {
            lines.push(entry);
        }
    }

    if let Some(parent) = cfg_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut content = lines.join("\n");
    content.push('\n');
    std::fs::write(cfg_path, content)
}

fn write_properties(cfg_path: &Path, pairs: &[(&str, String)]) -> std::io::Result<()> {
    upsert_rad_properties(cfg_path, pairs)
}

/// Returns `true` when auto-updating launcher and versions is enabled.
#[must_use]
pub fn is_auto_update_enabled(cfg_path: &Path) -> bool {
    for arg in std::env::args_os().skip(1) {
        if arg == OsStr::new("--no-auto-update") {
            return false;
        }
        if arg == OsStr::new("--auto-update") {
            return true;
        }
    }
    if std::env::var("RADBYTE_NO_AUTO_UPDATE").is_ok_and(|v| is_truthy(&v)) {
        return false;
    }
    if let Ok(val) = std::env::var("RADBYTE_AUTO_UPDATE") {
        if is_falsy(&val) {
            return false;
        }
        if is_truthy(&val) {
            return true;
        }
    }
    read_bool_property(cfg_path, "auto-update", true)
}

/// Returns the background update check interval in minutes (clamped to `1..=10080`).
#[must_use]
pub fn get_auto_update_interval_minutes(cfg_path: &Path) -> u64 {
    if let Ok(val) = std::env::var("RADBYTE_AUTO_UPDATE_INTERVAL_MINUTES")
        && let Ok(mins) = val.trim().parse::<u64>()
    {
        return mins.clamp(
            MIN_AUTO_UPDATE_INTERVAL_MINUTES,
            MAX_AUTO_UPDATE_INTERVAL_MINUTES,
        );
    }
    read_property(cfg_path, "auto-update-interval-minutes")
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(DEFAULT_AUTO_UPDATE_INTERVAL_MINUTES, |m| {
            m.clamp(
                MIN_AUTO_UPDATE_INTERVAL_MINUTES,
                MAX_AUTO_UPDATE_INTERVAL_MINUTES,
            )
        })
}

/// Returns `true` when launcher self-updates are enabled.
#[must_use]
pub fn is_auto_update_launcher_enabled(cfg_path: &Path) -> bool {
    read_bool_property(cfg_path, "auto-update-launcher", true)
}

/// Returns `true` when Minecraft version module updates are enabled.
#[must_use]
pub fn is_auto_update_versions_enabled(cfg_path: &Path) -> bool {
    read_bool_property(cfg_path, "auto-update-versions", true)
}

/// Returns `true` when GitHub update checks for Radons in `radons/` are enabled.
#[must_use]
pub fn is_auto_update_radons_enabled(cfg_path: &Path) -> bool {
    read_bool_property(cfg_path, "auto-update-radons", true)
}

/// Returns `true` when automatic restart to apply a staged launcher update is enabled.
#[must_use]
pub fn is_auto_update_auto_restart_enabled(cfg_path: &Path) -> bool {
    read_bool_property(cfg_path, "auto-update-auto-restart", true)
}

/// Returns the maximum online players allowed before automatic update restart (`auto-update-max-players`).
#[must_use]
pub fn get_auto_update_max_players(cfg_path: &Path) -> u64 {
    read_property(cfg_path, "auto-update-max-players")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_AUTO_UPDATE_MAX_PLAYERS)
}

/// Returns the delay in seconds after staging an update before automatic restart (`auto-update-delay-secs`).
#[must_use]
pub fn get_auto_update_delay_secs(cfg_path: &Path) -> u64 {
    read_property(cfg_path, "auto-update-delay-secs")
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(DEFAULT_AUTO_UPDATE_DELAY_SECS, |s| {
            s.min(MAX_AUTO_UPDATE_DELAY_SECS)
        })
}

/// Loads all granular auto-update settings from `cfg_path` (`rad.properties`).
#[must_use]
pub fn load_auto_update_settings(cfg_path: &Path) -> AutoUpdateSettings {
    AutoUpdateSettings {
        enabled: is_auto_update_enabled(cfg_path),
        interval_minutes: get_auto_update_interval_minutes(cfg_path),
        launcher: is_auto_update_launcher_enabled(cfg_path),
        versions: is_auto_update_versions_enabled(cfg_path),
        radons: is_auto_update_radons_enabled(cfg_path),
        auto_restart: is_auto_update_auto_restart_enabled(cfg_path),
        max_players: get_auto_update_max_players(cfg_path),
        delay_secs: get_auto_update_delay_secs(cfg_path),
    }
}

/// Persists all granular auto-update settings in `cfg_path` (`rad.properties`).
pub fn save_auto_update_settings(
    cfg_path: &Path,
    settings: &AutoUpdateSettings,
) -> std::io::Result<()> {
    let interval = settings.interval_minutes.clamp(
        MIN_AUTO_UPDATE_INTERVAL_MINUTES,
        MAX_AUTO_UPDATE_INTERVAL_MINUTES,
    );
    let delay_secs = settings.delay_secs.min(MAX_AUTO_UPDATE_DELAY_SECS);
    let b = |v: bool| if v { "true" } else { "false" }.to_owned();
    write_properties(
        cfg_path,
        &[
            ("auto-update", b(settings.enabled)),
            ("auto-update-interval-minutes", interval.to_string()),
            ("auto-update-launcher", b(settings.launcher)),
            ("auto-update-versions", b(settings.versions)),
            ("auto-update-radons", b(settings.radons)),
            ("auto-update-auto-restart", b(settings.auto_restart)),
            ("auto-update-max-players", settings.max_players.to_string()),
            ("auto-update-delay-secs", delay_secs.to_string()),
        ],
    )
}

/// Resolves `rad.properties` alongside `service_cfg_path` (or returns `service_cfg_path` if it already targets `rad.properties`).
#[must_use]
pub fn rad_properties_path_for(service_cfg_path: &Path) -> std::path::PathBuf {
    if service_cfg_path.file_name().and_then(|n| n.to_str()) == Some("rad.properties") {
        service_cfg_path.to_path_buf()
    } else {
        service_cfg_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("rad.properties")
    }
}

/// Ensures `rad.properties` exists with default auto-update settings (and backfills any missing
/// keys on existing files); if `service_cfg_path` does not exist yet and `rad.properties` contains
/// legacy service keys (`markers`), copies them to `service_cfg_path`.
pub fn ensure_rad_and_migrate_legacy(
    service_cfg_path: &Path,
    rad_cfg_path: &Path,
    legacy_markers: &[&str],
) {
    if !rad_cfg_path.exists() {
        let _ = save_auto_update_settings(rad_cfg_path, &AutoUpdateSettings::default());
        return;
    }
    if !service_cfg_path.exists()
        && service_cfg_path != rad_cfg_path
        && let Ok(legacy) = std::fs::read_to_string(rad_cfg_path)
        && legacy_markers.iter().any(|m| legacy.contains(m))
    {
        let _ = std::fs::write(service_cfg_path, legacy);
    }
    let missing_new_keys = read_property(rad_cfg_path, "auto-update-auto-restart").is_none()
        || read_property(rad_cfg_path, "auto-update-max-players").is_none()
        || read_property(rad_cfg_path, "auto-update-delay-secs").is_none();
    if missing_new_keys {
        let settings = load_auto_update_settings(rad_cfg_path);
        let _ = save_auto_update_settings(rad_cfg_path, &settings);
    }
}

/// Persists `auto-update=true|false` in `cfg_path` (`rad.properties`), preserving existing lines.
pub fn set_auto_update_setting(cfg_path: &Path, enabled: bool) -> std::io::Result<()> {
    let value = if enabled { "true" } else { "false" }.to_owned();
    write_properties(cfg_path, &[("auto-update", value)])
}

fn staged_update_paths()
-> Result<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut new_os = exe.as_os_str().to_owned();
    new_os.push(".new");
    let new_path = std::path::PathBuf::from(new_os);

    let mut tag_os = new_path.as_os_str().to_owned();
    tag_os.push(".tag");
    let tag_path = std::path::PathBuf::from(tag_os);

    Ok((exe, new_path, tag_path))
}

/// Removes any leftover `.old` executable left behind by a previous Windows self-update.
pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let mut old = exe.as_os_str().to_owned();
        old.push(".old");
        let old_path = std::path::PathBuf::from(old);
        if old_path.is_file() {
            let _ = std::fs::remove_file(old_path);
        }
    }
}

/// Removes a staged `.new` update if its recorded tag is not newer than `current_version`.
pub fn cleanup_stale_staged_update(current_version: &str) {
    let Ok((_, new_path, tag_path)) = staged_update_paths() else {
        return;
    };
    if !new_path.is_file() {
        let _ = std::fs::remove_file(&tag_path);
        return;
    }
    if let Ok(tag) = std::fs::read_to_string(&tag_path)
        && !is_newer_version(tag.trim(), current_version)
    {
        let _ = std::fs::remove_file(&new_path);
        let _ = std::fs::remove_file(&tag_path);
    }
}

/// Returns the tag recorded for a staged `<current_exe>.new` binary, if any.
#[must_use]
pub fn staged_binary_update_tag() -> Option<String> {
    let (_, new_path, tag_path) = staged_update_paths().ok()?;
    if !new_path.is_file() {
        return None;
    }
    let tag = std::fs::read_to_string(tag_path).ok()?;
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Streams `reader` directly to `dest` via a temporary file in bounded 64 KiB chunks and returns `(size_bytes, sha256_hex)`.
pub fn stream_reader_to_file<R: std::io::Read>(
    mut reader: R,
    dest: &Path,
    max_bytes: usize,
    executable: bool,
) -> Result<(u64, String), String> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut tmp_os = dest.as_os_str().to_owned();
    tmp_os.push(format!(".tmp.{}", std::process::id()));
    let tmp_path = std::path::PathBuf::from(tmp_os);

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
    if executable {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755));
    }
    #[cfg(not(unix))]
    let _ = executable;

    // Validate the magic header on the temporary file *before* renaming it
    // over `dest`: a corrupt download must never replace the existing
    // (possibly valid) staged file. `<4`-byte payloads are a clean error.
    if let Err(e) = validate_file_magic_header(&tmp_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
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

/// Updates the `version = "..."` field inside a Radon `.toml` manifest after downloading a newer binary.
pub fn update_radon_manifest_version(
    manifest_path: &Path,
    new_version: &str,
) -> Result<(), String> {
    let raw = std::fs::read_to_string(manifest_path).map_err(|e| e.to_string())?;
    let clean = new_version.trim().trim_start_matches(['v', 'V']);
    let mut updated = String::with_capacity(raw.len() + 16);
    let mut replaced = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if !replaced && trimmed.starts_with("version") && trimmed[7..].trim_start().starts_with('=')
        {
            updated.push_str(&format!("version = \"{clean}\"\n"));
            replaced = true;
        } else {
            updated.push_str(line);
            updated.push('\n');
        }
    }
    if !replaced {
        return Err("version field not found in radon manifest".into());
    }
    std::fs::write(manifest_path, updated).map_err(|e| e.to_string())
}

/// Streams `reader` directly to `<current_exe>.new` in bounded 64 KiB chunks without buffering the full binary in RAM.
pub fn stage_binary_update_from_reader<R: std::io::Read>(
    reader: R,
    max_bytes: usize,
    tag: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    let (_, new_path, tag_path) = staged_update_paths()?;
    stream_reader_to_file(reader, &new_path, max_bytes, true)?;
    if let Some(tag) = tag.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = std::fs::write(&tag_path, tag);
    } else {
        let _ = std::fs::remove_file(&tag_path);
    }
    Ok(new_path)
}

/// Writes `new_bytes` to `<current_exe>.new` so it can be applied on graceful restart.
pub fn stage_binary_update(new_bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    stage_binary_update_from_reader(std::io::Cursor::new(new_bytes), new_bytes.len(), None)
}

/// Returns `true` when a staged `<current_exe>.new` binary is ready to apply.
#[must_use]
pub fn has_staged_binary_update() -> bool {
    staged_update_paths().is_ok_and(|(_, new_path, _)| new_path.is_file())
}

/// Returns how many seconds have elapsed since `<current_exe>.new` was staged.
#[must_use]
pub fn staged_binary_age_secs() -> Option<u64> {
    let (_, new_path, _) = staged_update_paths().ok()?;
    if !new_path.is_file() {
        return None;
    }
    let modified = std::fs::metadata(&new_path).ok()?.modified().ok()?;
    Some(modified.elapsed().map_or(0, |d| d.as_secs()))
}

/// Pure policy check deciding whether an automatic update restart should trigger right now.
#[must_use]
pub fn should_trigger_auto_restart(
    auto_restart: bool,
    max_players: u64,
    delay_secs: u64,
    elapsed_secs: u64,
    online_players: usize,
) -> bool {
    auto_restart
        && elapsed_secs >= delay_secs
        && u64::try_from(online_players).unwrap_or(u64::MAX) <= max_players
}

/// Returns `true` when a staged launcher update is ready, `auto-update-auto-restart` is enabled,
/// `auto-update-delay-secs` have elapsed since staging, and `online_players <= auto-update-max-players`.
#[must_use]
pub fn should_auto_restart_now(cfg_path: &Path, online_players: usize) -> bool {
    if !is_auto_update_enabled(cfg_path)
        || !is_auto_update_launcher_enabled(cfg_path)
        || !has_staged_binary_update()
    {
        return false;
    }
    let settings = load_auto_update_settings(cfg_path);
    let Some(elapsed_secs) = staged_binary_age_secs() else {
        return false;
    };
    should_trigger_auto_restart(
        settings.auto_restart,
        settings.max_players,
        settings.delay_secs,
        elapsed_secs,
        online_players,
    )
}

static PROMOTED_IN_PROCESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// True when this process already promoted (and thus checksum-verified)
/// its staged binary onto the executable path.
#[must_use]
pub fn promoted_in_process() -> bool {
    PROMOTED_IN_PROCESS.load(std::sync::atomic::Ordering::SeqCst)
}

/// Fail-closed verification of a pre-staged launcher update
/// (`<current_exe>.new`) at apply time (§1.4), mirroring the
/// `verify_pre_staged_update` pattern already used by RadProxy's
/// `main.rs`: the tag recorded at staging time selects the release
/// asset, which must verify against the release `SHA256SUMS`
/// manifest (tags `> v0.17.0` carrying one) or its legacy `.sha256`
/// sidecar (older tags), removing the staged file on any failure.
/// A missing recorded tag, an unavailable client/target, or a
/// failed/missing checksum source is an `Err` — callers must not
/// apply the staged binary in that case.
///
/// Returns `Ok` without touching the network when this process
/// already promoted (and thus verified) the staged binary.
#[cfg(feature = "updater")]
pub fn verify_pre_staged_update(
    user_agent: &str,
    asset_prefix: &str,
    repo: &str,
) -> Result<(), String> {
    if promoted_in_process() {
        return Ok(());
    }
    let (_, staged_path, tag_path) = staged_update_paths()?;
    if !staged_path.is_file() {
        return Err("No staged update binary found".into());
    }
    let Some(tag) = staged_binary_update_tag() else {
        // Without a recorded tag the staged binary can never be verified:
        // discard it (and any empty tag file) instead of leaving it on disk.
        let _ = std::fs::remove_file(&staged_path);
        let _ = std::fs::remove_file(&tag_path);
        return Err("staged update has no recorded tag; refusing unverified apply".into());
    };
    // Anti-downgrade gate: this function has no current-version
    // parameter, so compare against RadCore's own version (the whole
    // workspace is version-lockstep). Equal/older staged tags refuse.
    if !staged_tag_is_newer(&tag, env!("CARGO_PKG_VERSION")) {
        // A staged binary that is not newer can never be applied: remove
        // it (and its tag) so it is not re-checked on every update cycle.
        let _ = std::fs::remove_file(&staged_path);
        let _ = std::fs::remove_file(&tag_path);
        return Err(format!(
            "staged update tag {tag} is not newer than current version {}; refusing to apply",
            env!("CARGO_PKG_VERSION")
        ));
    }
    let (target, _, _) = target_info().map_err(|e| e.to_string())?;
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    let asset = format!("{asset_prefix}-{target}{exe_ext}");
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(user_agent)
        .build()
        .map_err(|e| e.to_string())?;
    verify_staged_binary_for_release(&client, repo, &tag, &asset, &staged_path)
}

/// Atomically promotes a staged `.new` binary into the running executable path on disk,
/// returning the updated executable path without restarting the process.
pub fn promote_staged_binary_on_disk() -> Result<std::path::PathBuf, String> {
    let (exe, new_path, tag_path) = staged_update_paths()?;
    if !new_path.is_file() {
        if PROMOTED_IN_PROCESS.load(std::sync::atomic::Ordering::SeqCst) && exe.is_file() {
            return Ok(exe);
        }
        return Err("No staged update binary found".into());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&new_path, std::fs::Permissions::from_mode(0o755));
    }

    let mut old_os = exe.as_os_str().to_owned();
    old_os.push(".old");
    let old_path = std::path::PathBuf::from(old_os);

    if old_path.exists() {
        let _ = std::fs::remove_file(&old_path);
    }
    #[cfg(windows)]
    {
        std::fs::rename(&exe, &old_path)
            .map_err(|e| format!("Failed to stage old executable: {e}"))?;
    }
    if let Err(e) = std::fs::rename(&new_path, &exe) {
        #[cfg(windows)]
        let _ = std::fs::rename(&old_path, &exe);
        return Err(format!("Failed to install updated executable: {e}"));
    }
    let _ = std::fs::remove_file(&tag_path);
    PROMOTED_IN_PROCESS.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(exe)
}

/// Atomically swaps the staged `.new` binary into place and relaunches the current executable.
pub fn apply_staged_binary_and_restart() -> Result<(), String> {
    let exe = promote_staged_binary_on_disk()?;

    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(unix)]
    {
        crate::hot_upgrade::exec_with_etxtbsy_retry(&exe, &args)
            .map_err(|err| format!("Updated binary saved, but failed to exec relaunch: {err}"))
    }
    #[cfg(not(unix))]
    {
        let child = std::process::Command::new(&exe)
            .args(args)
            .spawn()
            .map_err(|e| format!("Updated binary saved, but failed to relaunch: {e}"))?;
        drop(child);
        std::process::exit(0);
    }
}

/// Replaces the current executable on disk with `new_bytes`, spawns the updated binary, and exits.
pub fn replace_current_binary_and_restart(new_bytes: &[u8]) -> Result<(), String> {
    stage_binary_update(new_bytes)?;
    apply_staged_binary_and_restart()
}

/// Formats a canonical, grouped `rad.properties` file shared across all RadByte launchers.
#[must_use]
pub fn format_canonical_rad_properties(
    settings: &AutoUpdateSettings,
    extra: &[(&str, &str)],
) -> String {
    let mut out = String::from(
        "# ==============================================================================\n\
         # rad.properties — Canonical RadByte Launcher Configuration\n\
         # ==============================================================================\n\n\
         [auto-update]\n",
    );
    out.push_str(&format!("auto-update={}\n", settings.enabled));
    out.push_str(&format!(
        "auto-update-interval-minutes={}\n",
        settings.interval_minutes
    ));
    out.push_str(&format!("auto-update-launcher={}\n", settings.launcher));
    out.push_str(&format!("auto-update-versions={}\n", settings.versions));
    out.push_str(&format!(
        "auto-update-auto-restart={}\n",
        settings.auto_restart
    ));
    if !extra.is_empty() {
        out.push_str("\n[launcher]\n");
        for (k, v) in extra {
            out.push_str(&format!("{k}={v}\n"));
        }
    }
    out
}

/// Selects the highest SemVer tag from an iterator of release tag strings.
#[must_use]
pub fn select_highest_semver_tag<'a>(tags: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut best: Option<(String, (u64, u64, u64))> = None;
    for raw in tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(ver) = parse_semver(trimmed) else {
            continue;
        };
        if best.as_ref().is_none_or(|(_, best_ver)| ver > *best_ver) {
            best = Some((trimmed.to_owned(), ver));
        }
    }
    best.map(|(tag, _)| tag)
}

/// Fetches the latest non-draft release tag from GitHub (checking `/releases?per_page=5` first, then `/releases/latest`).
#[cfg(feature = "updater")]
pub fn fetch_latest_release_tag(
    client: &reqwest::blocking::Client,
    repo: &str,
) -> Result<String, String> {
    let cb = cache_bust_param();
    let list_url = format!("https://api.github.com/repos/{repo}/releases?per_page=5&_cb={cb}");
    if let Ok(releases) = client
        .get(&list_url)
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json::<Vec<serde_json::Value>>())
    {
        let tags = releases.iter().filter_map(|rel| {
            if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
                return None;
            }
            rel.get("tag_name").and_then(|v| v.as_str())
        });
        if let Some(best) = select_highest_semver_tag(tags) {
            return Ok(best);
        }
    }

    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let api_err = match client
        .get(&api_url)
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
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
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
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

/// Checks and downloads newer `.wasm` releases for Radons in `radons_dir`; returns `true` if any Radon was updated.
#[cfg(feature = "updater")]
pub fn check_and_update_radons(
    api_client: &reqwest::blocking::Client,
    dl_client: &reqwest::blocking::Client,
    radons_dir: &Path,
) -> bool {
    let mut updated_any = false;
    for target in scan_radon_github_targets(radons_dir) {
        // Defense in depth (§4.4): `scan_radon_github_targets` already
        // rejects unsafe ids, but never build a destination path from
        // an unsanitized id here either.
        if !is_valid_radon_id(&target.id) {
            tracing::warn!(
                radon_id = %target.id,
                repo = %target.repo,
                "skipping Radon auto-update with unsafe id"
            );
            continue;
        }
        if let Ok(latest_tag) = fetch_latest_release_tag(api_client, &target.repo)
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
            // Download to staging and verify before replacing the
            // installed .wasm, so a checksum failure keeps the old one.
            let staging = wasm_dest.with_extension("download");
            let downloaded = dl_client
                .get(&url)
                .send()
                .and_then(|r| r.error_for_status())
                .is_ok_and(|resp| {
                    stream_reader_to_file(resp, &staging, 32 * 1024 * 1024, false).is_ok()
                });
            // Third-party Radons come from arbitrary GitHub repos
            // that do not publish RadByte's `SHA256SUMS` manifest, so
            // this path intentionally keeps legacy per-asset sidecar
            // verification (separated from the manifest path below).
            let verified =
                downloaded && verify_staged_binary_sidecar(dl_client, &url, &staging).is_ok();
            // Install with backup + manifest rollback: never leave the
            // new .wasm installed under the old manifest version.
            let backup = wasm_dest.with_extension("bak");
            let _ = std::fs::remove_file(&backup);
            let had_existing = wasm_dest.exists() && std::fs::rename(&wasm_dest, &backup).is_ok();
            let installed = verified && std::fs::rename(&staging, &wasm_dest).is_ok();
            let manifest_ok = installed
                && update_radon_manifest_version(&target.manifest_path, &latest_tag).is_ok();
            if manifest_ok {
                let _ = std::fs::remove_file(&backup);
                updated_any = true;
                tracing::info!(
                    radon = %target.id,
                    current = %target.version,
                    latest = %latest_tag,
                    repo = %target.repo,
                    "auto-updated Radon from GitHub"
                );
            } else {
                let _ = std::fs::remove_file(&staging);
                if installed {
                    let _ = std::fs::remove_file(&wasm_dest);
                }
                if had_existing {
                    let _ = std::fs::rename(&backup, &wasm_dest);
                }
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
    updated_any
}

/// Checks GitHub Releases and streams a newer launcher binary to `<current_exe>.new`.
#[cfg(feature = "updater")]
pub fn check_and_stage_launcher_update(
    current_version: &str,
    user_agent: &str,
    asset_prefix: &str,
    repo: &str,
) -> Result<Option<String>, String> {
    let api_client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(15))
        .user_agent(user_agent)
        .build()
        .map_err(|e| e.to_string())?;
    let dl_client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(120))
        .user_agent(user_agent)
        .build()
        .unwrap_or_else(|_| api_client.clone());
    check_and_stage_launcher_with_clients(
        &api_client,
        &dl_client,
        current_version,
        asset_prefix,
        repo,
    )
}

#[cfg(feature = "updater")]
fn cache_bust_param() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(feature = "updater")]
fn release_has_asset(rel: &serde_json::Value, asset_name: &str) -> bool {
    rel.get("assets")
        .and_then(|v| v.as_array())
        .is_some_and(|assets| {
            assets.iter().any(|a| {
                a.get("name").and_then(|n| n.as_str()) == Some(asset_name)
                    && a.get("size").and_then(|s| s.as_u64()).unwrap_or(0) > 0
            })
        })
}

/// Checks GitHub Releases using pre-built clients and returns the highest SemVer tag that has `asset_name`.
#[cfg(feature = "updater")]
fn fetch_latest_release_tag_with_asset(
    client: &reqwest::blocking::Client,
    repo: &str,
    asset_name: &str,
) -> Option<String> {
    let cb = cache_bust_param();
    let api_url = format!("https://api.github.com/repos/{repo}/releases?per_page=10&_cb={cb}");
    let releases: Vec<serde_json::Value> = client
        .get(&api_url)
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .send()
        .and_then(|r| r.error_for_status())
        .ok()?
        .json()
        .ok()?;
    let matching_tags = releases.iter().filter_map(|rel| {
        if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
            return None;
        }
        let tag = rel.get("tag_name").and_then(|v| v.as_str())?;
        release_has_asset(rel, asset_name).then_some(tag)
    });
    select_highest_semver_tag(matching_tags)
}

/// Detailed result of checking GitHub Releases for a launcher update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    /// Running version is already `>=` the highest published GitHub release.
    UpToDate,
    /// A newer release tag exists on GitHub, but the platform binary asset is not uploaded yet.
    Building {
        /// The newer release tag discovered on GitHub.
        tag: String,
        /// The exact expected platform asset filename that was missing.
        asset: String,
    },
    /// A newer release binary was downloaded/staged and is ready to apply.
    Staged {
        /// The release tag that was staged.
        tag: String,
    },
}

/// Decision produced by [`PendingAssetTracker`] for each update check tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetWaitDecision {
    /// No newer release is available.
    UpToDate,
    /// Release tag exists, but the target binary asset is not published yet (e.g. 404).
    WaitingForAsset {
        /// Pending release tag.
        tag: String,
        /// Missing platform asset filename.
        asset: String,
        /// Current consecutive wait attempt (1-based).
        attempt: u32,
        /// Recommended backoff before the next check in seconds.
        next_retry_secs: u64,
    },
    /// Binary asset is staged and ready to apply.
    ReadyToApply {
        /// Release tag ready to apply.
        tag: String,
    },
    /// Exceeded `max_attempts` waiting for the platform asset.
    GiveUp {
        /// Release tag that timed out waiting for its asset.
        tag: String,
        /// Missing platform asset filename.
        asset: String,
    },
}

/// Tracks a pending release tag while waiting for its platform binary asset to be published.
#[derive(Clone, Debug)]
pub struct PendingAssetTracker {
    pending_tag: Option<String>,
    attempts: u32,
    max_attempts: u32,
    base_backoff_secs: u64,
    max_backoff_secs: u64,
}

impl Default for PendingAssetTracker {
    fn default() -> Self {
        Self::new(10, 30, 600)
    }
}

impl PendingAssetTracker {
    /// Creates a new [`PendingAssetTracker`] with bounded attempts and exponential backoff.
    #[must_use]
    pub const fn new(max_attempts: u32, base_backoff_secs: u64, max_backoff_secs: u64) -> Self {
        Self {
            pending_tag: None,
            attempts: 0,
            max_attempts,
            base_backoff_secs,
            max_backoff_secs,
        }
    }

    /// Advances the tracker state from an [`UpdateCheckOutcome`].
    pub fn on_outcome(&mut self, outcome: UpdateCheckOutcome) -> AssetWaitDecision {
        match outcome {
            UpdateCheckOutcome::UpToDate => {
                self.pending_tag = None;
                self.attempts = 0;
                AssetWaitDecision::UpToDate
            }
            UpdateCheckOutcome::Staged { tag } => {
                self.pending_tag = None;
                self.attempts = 0;
                AssetWaitDecision::ReadyToApply { tag }
            }
            UpdateCheckOutcome::Building { tag, asset } => {
                if self.pending_tag.as_deref() != Some(&tag) {
                    self.pending_tag = Some(tag.clone());
                    self.attempts = 1;
                } else {
                    self.attempts = self.attempts.saturating_add(1);
                }
                if self.attempts > self.max_attempts {
                    return AssetWaitDecision::GiveUp { tag, asset };
                }
                let shift = self.attempts.saturating_sub(1).min(6);
                let next_retry_secs = self
                    .base_backoff_secs
                    .saturating_mul(1u64 << shift)
                    .min(self.max_backoff_secs);
                AssetWaitDecision::WaitingForAsset {
                    tag,
                    asset,
                    attempt: self.attempts,
                    next_retry_secs,
                }
            }
        }
    }
}

/// Checks for a newer launcher release and stages it, returning detailed status.
#[cfg(feature = "updater")]
pub fn check_and_stage_launcher_update_detailed(
    current_version: &str,
    user_agent: &str,
    asset_prefix: &str,
    repo: &str,
) -> Result<UpdateCheckOutcome, String> {
    let api_client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(15))
        .user_agent(user_agent)
        .build()
        .map_err(|e| format!("failed to create HTTP client: {e}"))?;
    let dl_client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(120))
        .user_agent(user_agent)
        .build()
        .unwrap_or_else(|_| api_client.clone());
    check_and_stage_launcher_detailed_with_clients(
        &api_client,
        &dl_client,
        current_version,
        asset_prefix,
        repo,
    )
}

/// Shared manual launcher update pipeline used by console `update` commands across launchers.
#[cfg(feature = "updater")]
pub fn run_manual_launcher_update(
    launcher_name: &str,
    current_version: &str,
    user_agent: &str,
    asset_prefix: &str,
    repo: &str,
) -> Result<bool, String> {
    if has_staged_binary_update() {
        // Fail closed (§1.4): verify a pre-staged binary (possibly
        // staged by an older build or another launcher path) before
        // applying it. If the tag/client is unavailable or the
        // checksum check fails, `verify_pre_staged_update` errors and
        // the staged binary is NOT applied.
        verify_pre_staged_update(user_agent, asset_prefix, repo)?;
        tracing::info!(
            launcher = launcher_name,
            "applying staged update and restarting..."
        );
        apply_staged_binary_and_restart()?;
        return Ok(true);
    }
    tracing::info!(
        launcher = launcher_name,
        current_version,
        "checking for updates..."
    );
    match check_and_stage_launcher_update_detailed(current_version, user_agent, asset_prefix, repo)?
    {
        UpdateCheckOutcome::Staged { tag } => {
            tracing::info!(
                launcher = launcher_name,
                version = %tag,
                "downloaded update; restarting..."
            );
            // Re-verify at apply time (§1.4), not only at staging:
            // the staged file may have been replaced since download.
            verify_pre_staged_update(user_agent, asset_prefix, repo)?;
            apply_staged_binary_and_restart()?;
            Ok(true)
        }
        UpdateCheckOutcome::Building { tag, asset } => {
            tracing::info!(
                launcher = launcher_name,
                version = %tag,
                asset = %asset,
                "new release detected; waiting for binary asset to finish building"
            );
            Ok(false)
        }
        UpdateCheckOutcome::UpToDate => {
            tracing::info!(
                launcher = launcher_name,
                current_version,
                "already up to date"
            );
            Ok(false)
        }
    }
}

/// Maximum accepted `<asset>.sha256` sidecar size in bytes
/// (`"<64hex>  <name>\n"` needs well under this).
#[cfg(feature = "updater")]
const MAX_SIDECAR_BYTES: u64 = 4096;

/// Maximum accepted release `SHA256SUMS` manifest size in bytes
/// (256 KiB covers ~2500 asset lines at ~85 bytes each).
#[cfg(feature = "updater")]
pub const MAX_SHA256SUMS_BYTES: u64 = 256 * 1024;

/// Ed25519 public key that must have signed the release `SHA256S`
/// manifest (`SHA256S.sig`).
///
/// Pinned during the owner's key ceremony (`rad-tools release keygen`,
/// 2026-12): the corresponding private key lives in the
/// `RADBYTE_RELEASE_SIGNING_KEY` GitHub Secret and signs `SHA256S` in
/// `release.yml`. Releases at `>= 0.18.0` are verified against this key
/// (fail-closed when `SHA256S.sig` is missing or invalid); older tags
/// keep their historic manifest behaviour.
pub const RELEASE_VERIFYING_KEY: Option<[u8; 32]> = Some([
    0xd1, 0x7b, 0x7a, 0xa7, 0x69, 0xd0, 0x8c, 0xcc, 0xe8, 0xdf, 0xc1, 0xa4, 0x20, 0x9c, 0x6f, 0x4d,
    0x41, 0x6b, 0x71, 0xc6, 0xd0, 0x70, 0x85, 0x3e, 0x52, 0x8c, 0xff, 0x0f, 0x00, 0xb2, 0xf3, 0x78,
]);

/// Maximum accepted `SHA256S.sig` size in bytes. A genuine Ed25519
/// signature is 64 bytes; the cap only bounds hostile/compromised
/// responses before [`verify_release_signature`] rejects them.
pub const MAX_RELEASE_SIGNATURE_BYTES: u64 = 256;

/// Verifies an Ed25519 signature over the raw bytes of a release
/// `SHA256S` manifest against the 32-byte public key `key`.
///
/// Pure and network-free so it can be unit-tested directly. The
/// signature must be exactly 64 bytes; any other length, an invalid
/// public key, or a failed verification is a
/// [`crate::error::Error::Crypto`] error.
pub fn verify_release_signature(
    manifest: &[u8],
    signature: &[u8],
    key: [u8; 32],
) -> crate::error::Result<()> {
    use ed25519_dalek::Verifier as _;
    if signature.len() != 64 {
        return Err(crate::error::Error::Crypto(format!(
            "release signature must be exactly 64 bytes, got {} bytes",
            signature.len()
        )));
    }
    let verifying_key = ed25519_dalek::VerifyingKey::from_bytes(&key)
        .map_err(|e| crate::error::Error::Crypto(format!("invalid release verifying key: {e}")))?;
    let signature_bytes: [u8; 64] = signature.try_into().map_err(|_| {
        crate::error::Error::Crypto(format!(
            "release signature must be exactly 64 bytes, got {} bytes",
            signature.len()
        ))
    })?;
    let signature = ed25519_dalek::Signature::from_bytes(&signature_bytes);
    verifying_key.verify(manifest, &signature).map_err(|_| {
        crate::error::Error::Crypto("release signature verification failed".to_owned())
    })?;
    Ok(())
}

/// Reads a response body with a hard size cap, so a hostile or
/// compromised endpoint cannot OOM the updater with a huge response.
/// Reads at most `cap + 1` bytes; more than the cap is an `Err`.
#[cfg(feature = "updater")]
fn read_text_capped<R: std::io::Read>(reader: R, cap: u64, what: &str) -> Result<String, String> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    reader
        .take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed reading {what}: {e}"))?;
    if buf.len() as u64 > cap {
        return Err(format!(
            "{what} exceeds {cap} byte cap; refusing oversized {what}"
        ));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Reads a sha256 sidecar body capped at [`MAX_SIDECAR_BYTES`].
#[cfg(feature = "updater")]
fn read_sidecar_text_capped<R: std::io::Read>(reader: R) -> Result<String, String> {
    read_text_capped(reader, MAX_SIDECAR_BYTES, "sha256 sidecar")
}

/// Reads a response body with a hard size cap, returning the raw bytes
/// (unlike [`read_text_capped`], no lossy UTF-8 conversion). Reads at
/// most `cap + 1` bytes; more than the cap is an `Err`.
#[cfg(feature = "updater")]
fn read_bytes_capped<R: std::io::Read>(reader: R, cap: u64, what: &str) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    reader
        .take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed reading {what}: {e}"))?;
    if buf.len() as u64 > cap {
        return Err(format!(
            "{what} exceeds {cap} byte cap; refusing oversized {what}"
        ));
    }
    Ok(buf)
}

/// Reads a `SHA256S.sig` body capped at [`MAX_RELEASE_SIGNATURE_BYTES`].
#[cfg(feature = "updater")]
fn read_release_signature_capped<R: std::io::Read>(reader: R) -> Result<Vec<u8>, String> {
    read_bytes_capped(reader, MAX_RELEASE_SIGNATURE_BYTES, "SHA256S signature")
}

/// Returns `true` when downloads from `tag` of a RadByte release must
/// verify against the single release `SHA256SUMS` manifest instead of
/// per-asset `.sha256` sidecars.
///
/// Boundary: `>= 0.17.1`. v0.17.0 was already published with per-asset
/// sidecars only (86 assets verified) and no `SHA256SUMS`, so
/// requiring the manifest for `0.17.0` itself would break updates to
/// it; the first release that ships `SHA256SUMS` is the next one
/// (`0.17.1` or later). Tags `<= 0.17.0` keep the legacy sidecar path.
/// An unparsable tag is treated as new (manifest required), failing
/// closed: RadByte release tags are SemVer, so anything else is not a
/// release this client should trust via the legacy fallback.
#[must_use]
pub fn manifest_required(tag: &str) -> bool {
    match parse_semver(tag) {
        Some(version) => version >= (0, 17, 1),
        None => true,
    }
}

/// Returns the release checksum manifest filename expected for `tag`:
/// `v0.17.1` shipped `SHA256SUMS`, while `>= v0.17.2` (and unparsable
/// tags, fail-closed) use `SHA256S`.
#[must_use]
pub fn manifest_filename_for_tag(tag: &str) -> &'static str {
    match parse_semver(tag) {
        Some((0, 17, 1)) => "SHA256SUMS",
        _ => "SHA256S",
    }
}

fn decode_hex32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    // `as_chunks` is not stable in the pinned 1.100 toolchain.
    #[allow(clippy::chunks_exact_to_as_chunks)]
    for (i, pair) in hex.as_bytes().chunks_exact(2).enumerate() {
        let hi = char::from(pair[0]).to_digit(16)?;
        let lo = char::from(pair[1]).to_digit(16)?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

#[cfg(feature = "updater")]
fn hex32_to_string(bytes: &[u8; 32]) -> String {
    bytes.iter().fold(String::with_capacity(64), |mut acc, b| {
        use std::fmt::Write;
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

/// Parses a release `SHA256SUMS` manifest (sha256sum format) into a
/// filename -> digest map. Strict and fail-closed: every line must be
/// `"<64hex>  <filename>"` (text marker, two spaces) or
/// `"<64hex> *<filename>"` (binary marker); malformed lines, invalid
/// hex, duplicate filenames, filenames containing `/`, `\` or `..`,
/// comment lines, blank lines, and an empty manifest are all `Err`.
/// Our generated manifest contains no comments, so none are accepted.
pub fn parse_sha256sums(text: &str) -> Result<std::collections::HashMap<String, [u8; 32]>, String> {
    use std::collections::HashMap;
    let mut map: HashMap<String, [u8; 32]> = HashMap::new();
    for (idx, line) in text.lines().enumerate() {
        let malformed =
            |why: &str| format!("malformed SHA256SUMS line {}: {why}: {line:?}", idx + 1);
        if line.is_empty() {
            return Err(malformed("empty line"));
        }
        let bytes = line.as_bytes();
        // 64 hex chars + separator (space + (' ' | '*')) + filename.
        if bytes.len() < 67 {
            return Err(malformed("line too short for <64hex><sep><filename>"));
        }
        let Some(digest) = decode_hex32(&line[..64]) else {
            return Err(malformed("first 64 chars are not hex"));
        };
        if bytes[64] != b' ' || !matches!(bytes[65], b' ' | b'*') {
            return Err(malformed("separator is not <space><space|*>"));
        }
        let filename = &line[66..];
        if filename.is_empty()
            || filename.trim() != filename
            || filename.contains('/')
            || filename.contains('\\')
            || filename.contains("..")
            || filename.bytes().any(|b| b.is_ascii_control())
        {
            return Err(malformed("unsafe or empty filename"));
        }
        if map.insert(filename.to_owned(), digest).is_some() {
            return Err(format!(
                "duplicate filename in SHA256SUMS line {}: {filename:?}",
                idx + 1
            ));
        }
    }
    if map.is_empty() {
        return Err("SHA256SUMS manifest is empty; refusing unverified update".to_owned());
    }
    Ok(map)
}

/// Looks up the expected digest for `asset_name` in a parsed
/// [`parse_sha256sums`] manifest; `Err` when absent.
pub fn lookup_sha256(
    map: &std::collections::HashMap<String, [u8; 32]>,
    asset_name: &str,
) -> Result<[u8; 32], String> {
    map.get(asset_name).copied().ok_or_else(|| {
        format!("no SHA256SUMS entry for asset {asset_name:?}; refusing unverified update")
    })
}

/// Streams a file through SHA-256 in bounded chunks (never reads the
/// whole staged file into RAM).
#[cfg(feature = "updater")]
fn hash_file_sha256(path: &Path) -> Result<[u8; 32], String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("open staged update: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("read staged update: {e}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize().into())
}

/// Legacy per-asset sidecar verification: verifies a freshly staged
/// binary against its `<asset>.sha256` sidecar next to `asset_url`.
/// Fail-closed (§1.4, interim until Ed25519 signing in §4.1): a
/// missing, unparsable, or unreachable sidecar is a hard failure, as
/// is a checksum mismatch. On any failure the staged file is removed
/// so a later check never applies an unverified binary.
///
/// Used for RadByte releases `<= v0.17.0` (see [`manifest_required`])
/// and, unchanged, for third-party Radon updates from arbitrary
/// GitHub repositories that do not publish our `SHA256SUMS` manifest.
#[cfg(feature = "updater")]
pub fn verify_staged_binary_sidecar(
    dl_client: &reqwest::blocking::Client,
    asset_url: &str,
    staged_path: &Path,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let sidecar_url = format!("{asset_url}.sha256");
    // Capped read (never unbounded `.text()`): a hostile/compromised
    // endpoint returning gigabytes must not OOM the updater.
    let sidecar_resp = dl_client
        .get(&sidecar_url)
        .send()
        .and_then(|r| r.error_for_status());
    let sidecar_text = match sidecar_resp {
        Ok(resp) => match read_sidecar_text_capped(resp) {
            Ok(text) => text,
            Err(e) => {
                let _ = std::fs::remove_file(staged_path);
                return Err(format!(
                    "failed to fetch sha256 sidecar {sidecar_url}: {e}; refusing to apply unverified update"
                ));
            }
        },
        Err(e) => {
            let _ = std::fs::remove_file(staged_path);
            return Err(format!(
                "failed to fetch sha256 sidecar {sidecar_url}: {e}; refusing to apply unverified update"
            ));
        }
    };
    let expected = sidecar_text
        .split_whitespace()
        .next()
        .map(str::to_ascii_lowercase)
        .filter(|token| token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()));
    let Some(expected) = expected else {
        let _ = std::fs::remove_file(staged_path);
        return Err(format!(
            "no usable sha256 sidecar at {sidecar_url}; refusing to apply unverified update"
        ));
    };
    // Any verification failure discards the staged binary, so a later
    // check never applies an unverified file left behind.
    fn discard_on_error<T>(result: Result<T, String>, path: &Path) -> Result<T, String> {
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result
    }
    let mut file = discard_on_error(
        std::fs::File::open(staged_path).map_err(|e| format!("open staged update: {e}")),
        staged_path,
    )?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = discard_on_error(
            file.read(&mut buf)
                .map_err(|e| format!("read staged update: {e}")),
            staged_path,
        )?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let actual = hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut acc, b| {
            use std::fmt::Write;
            let _ = write!(acc, "{b:02x}");
            acc
        });
    if actual != expected {
        let _ = std::fs::remove_file(staged_path);
        return Err(format!(
            "staged update sha256 mismatch (expected {expected}, got {actual}); refusing to apply"
        ));
    }
    tracing::info!(%asset_url, "staged update verified against sha256 sidecar");
    Ok(())
}

/// Fetches the raw bytes of a release `SHA256SUMS` manifest from `url`
/// with the [`MAX_SHA256SUMS_BYTES`] cap; non-200 (via
/// `error_for_status`) and oversize responses are `Err`. Raw bytes (not
/// lossy text) so a `SHA256S` signature can be verified over exactly
/// the bytes that were downloaded.
#[cfg(feature = "updater")]
fn fetch_sha256sums_bytes(
    dl_client: &reqwest::blocking::Client,
    url: &str,
) -> Result<Vec<u8>, String> {
    let resp = dl_client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("failed to fetch SHA256SUMS manifest {url}: {e}"))?;
    read_bytes_capped(resp, MAX_SHA256SUMS_BYTES, "SHA256SUMS manifest")
}

/// Returns `true` when `manifest_url` names the `SHA256S` manifest
/// (`>= 0.17.2`), as opposed to the `0.17.1` `SHA256SUMS` manifest or
/// any other URL. Only the `SHA256S` path carries a signature.
#[cfg(feature = "updater")]
fn is_sha256s_manifest_url(manifest_url: &str) -> bool {
    manifest_url == "SHA256S" || manifest_url.ends_with("/SHA256S")
}

/// When [`RELEASE_VERIFYING_KEY`] is configured and `manifest_url` is a
/// `SHA256S` URL, downloads `<manifest_url>.sig` (capped at
/// [`MAX_RELEASE_SIGNATURE_BYTES`]) and verifies it over the raw
/// manifest bytes `raw`. Callers must invoke this *before* parsing any
/// hashes from `raw`. Missing/unparsable/oversize signatures and
/// verification failures are fail-closed `Err`s. When no key is
/// configured (or this is not the `SHA256S` path) this is a no-op and
/// the previous, hash-only behaviour is preserved.
#[cfg(feature = "updater")]
fn verify_sha256s_signature_if_required(
    dl_client: &reqwest::blocking::Client,
    manifest_url: &str,
    raw: &[u8],
) -> Result<(), String> {
    let Some(key) = RELEASE_VERIFYING_KEY else {
        return Ok(());
    };
    if !is_sha256s_manifest_url(manifest_url) {
        return Ok(());
    }
    let sig_url = format!("{manifest_url}.sig");
    let resp = dl_client
        .get(&sig_url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| {
            format!(
                "failed to fetch SHA256S signature {sig_url}: {e}; refusing to apply unverified update"
            )
        })?;
    let signature = read_release_signature_capped(resp).map_err(|e| {
        format!(
            "failed to fetch SHA256S signature {sig_url}: {e}; refusing to apply unverified update"
        )
    })?;
    verify_release_signature(raw, &signature, key).map_err(|e| {
        format!(
            "SHA256S signature verification failed for {manifest_url}: {e}; refusing to apply unverified update"
        )
    })
}

/// Fetches the release checksum manifest (`SHA256S` for `>= 0.17.2`,
/// `SHA256SUMS` for `0.17.1`, capped at [`MAX_SHA256SUMS_BYTES`]); a
/// missing manifest (404), oversize body, or non-200 status is an `Err`.
/// For the `SHA256S` path with [`RELEASE_VERIFYING_KEY`] configured, the
/// detached `SHA256S.sig` signature is verified over the raw manifest
/// bytes first, and any failure is an `Err`.
#[cfg(feature = "updater")]
pub fn fetch_release_sha256sums(
    dl_client: &reqwest::blocking::Client,
    repo: &str,
    tag: &str,
) -> Result<String, String> {
    let manifest = manifest_filename_for_tag(tag);
    let url = format!("https://github.com/{repo}/releases/download/{tag}/{manifest}");
    let raw = fetch_sha256sums_bytes(dl_client, &url)?;
    verify_sha256s_signature_if_required(dl_client, &url, &raw)?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// Process-lifetime cache of parsed `SHA256SUMS` manifests, keyed by
/// the full manifest URL. Release assets are immutable once a tag is
/// published, so caching within (and across) update cycles of one
/// process is safe; keying by full URL also keeps tests using local
/// servers with unique ports from colliding. Bounded: cleared when
/// it grows past 8 entries.
#[cfg(feature = "updater")]
type ParsedSha256Sums = std::sync::Arc<std::collections::HashMap<String, [u8; 32]>>;
#[cfg(feature = "updater")]
type Sha256SumsCache = std::sync::Mutex<std::collections::HashMap<String, ParsedSha256Sums>>;

#[cfg(feature = "updater")]
static SHA256SUMS_CACHE: std::sync::OnceLock<Sha256SumsCache> = std::sync::OnceLock::new();

#[cfg(feature = "updater")]
fn sha256sums_cache() -> &'static Sha256SumsCache {
    SHA256SUMS_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Returns the parsed manifest for `manifest_url`, fetching and
/// caching it on first use in this process.
#[cfg(feature = "updater")]
fn get_cached_sha256sums(
    dl_client: &reqwest::blocking::Client,
    manifest_url: &str,
) -> Result<std::sync::Arc<std::collections::HashMap<String, [u8; 32]>>, String> {
    if let Ok(cache) = sha256sums_cache().lock()
        && let Some(hit) = cache.get(manifest_url)
    {
        return Ok(hit.clone());
    }
    let raw = fetch_sha256sums_bytes(dl_client, manifest_url)?;
    // Fail-closed: for the SHA256S path with a configured verifying
    // key, the detached signature must verify over the raw manifest
    // bytes *before* any hash is parsed (and nothing is cached on
    // failure). With no key configured this is a no-op.
    verify_sha256s_signature_if_required(dl_client, manifest_url, &raw)?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let parsed = std::sync::Arc::new(parse_sha256sums(&text)?);
    let mut cache = sha256sums_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() > 8 {
        cache.clear();
    }
    cache.insert(manifest_url.to_owned(), parsed.clone());
    Ok(parsed)
}

/// Verifies a staged file against `asset_name`'s entry in the
/// manifest at `manifest_url` (fetching/caching via
/// [`get_cached_sha256sums`]). Fail-closed like the sidecar path: any
/// fetch/parse/lookup/hash failure or mismatch removes the staged
/// file and returns `Err`.
#[cfg(feature = "updater")]
fn verify_staged_binary_sha256sums_url(
    dl_client: &reqwest::blocking::Client,
    manifest_url: &str,
    asset_name: &str,
    staged_path: &Path,
) -> Result<(), String> {
    let result = (|| -> Result<(), String> {
        let manifest = get_cached_sha256sums(dl_client, manifest_url)?;
        let expected = lookup_sha256(&manifest, asset_name)?;
        let actual = hash_file_sha256(staged_path)?;
        if actual != expected {
            return Err(format!(
                "staged update sha256 mismatch for {asset_name} (expected {}, got {}); refusing to apply",
                hex32_to_string(&expected),
                hex32_to_string(&actual)
            ));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(staged_path);
    }
    result?;
    tracing::info!(%manifest_url, asset = %asset_name, "staged update verified against SHA256SUMS manifest");
    Ok(())
}

/// Verifies a staged file against the checksum manifest of a RadByte
/// release (`SHA256S` for `>= 0.17.2`, `SHA256SUMS` for `0.17.1`).
/// The manifest is fetched once per URL per process (see the cache
/// note on `SHA256SUMS_CACHE`). Fail-closed: missing/unparsable
/// manifest, missing asset entry, or mismatch discards the staged
/// file and returns `Err`.
#[cfg(feature = "updater")]
pub fn verify_staged_binary_sha256sums(
    dl_client: &reqwest::blocking::Client,
    repo: &str,
    tag: &str,
    asset_name: &str,
    staged_path: &Path,
) -> Result<(), String> {
    let manifest = manifest_filename_for_tag(tag);
    let manifest_url = format!("https://github.com/{repo}/releases/download/{tag}/{manifest}");
    verify_staged_binary_sha256sums_url(dl_client, &manifest_url, asset_name, staged_path)
}

/// Verifies a staged RadByte release asset, dispatching on
/// [`manifest_required`]: tags `>= 0.17.1` (and unparsable tags) use
/// the `SHA256SUMS` manifest, older tags use the legacy per-asset
/// `.sha256` sidecar. This is the entry point for all RadByte's own
/// releases (launchers and version libraries).
#[cfg(feature = "updater")]
pub fn verify_staged_binary_for_release(
    dl_client: &reqwest::blocking::Client,
    repo: &str,
    tag: &str,
    asset_name: &str,
    staged_path: &Path,
) -> Result<(), String> {
    if manifest_required(tag) {
        verify_staged_binary_sha256sums(dl_client, repo, tag, asset_name, staged_path)
    } else {
        let asset_url = format!("https://github.com/{repo}/releases/download/{tag}/{asset_name}");
        verify_staged_binary_sidecar(dl_client, &asset_url, staged_path)
    }
}

/// Splits a GitHub release asset URL
/// (`https://github.com/{repo}/releases/download/{tag}/{asset}`) into
/// `(repo, tag, asset)`; `None` for any other shape.
#[cfg(feature = "updater")]
fn parse_release_asset_url(url: &str) -> Option<(&str, &str, &str)> {
    let rest = url.strip_prefix("https://github.com/")?;
    let (repo, after) = rest.split_once("/releases/download/")?;
    let (tag, asset) = after.split_once('/')?;
    if repo.is_empty() || tag.is_empty() || asset.is_empty() || asset.contains('/') {
        return None;
    }
    Some((repo, tag, asset))
}

/// Compatibility dispatcher retained under the historical name:
/// parses `asset_url` as a RadByte GitHub release asset URL and
/// delegates to [`verify_staged_binary_for_release`] (manifest for
/// new tags, sidecar for `<= v0.17.0`); any other URL shape falls
/// back to legacy sidecar verification
/// ([`verify_staged_binary_sidecar`]). New code should call the
/// explicit helpers; third-party Radon updates call the sidecar
/// verifier directly.
#[cfg(feature = "updater")]
pub fn verify_staged_binary_checksum(
    dl_client: &reqwest::blocking::Client,
    asset_url: &str,
    staged_path: &Path,
) -> Result<(), String> {
    match parse_release_asset_url(asset_url) {
        Some((repo, tag, asset)) => {
            verify_staged_binary_for_release(dl_client, repo, tag, asset, staged_path)
        }
        None => verify_staged_binary_sidecar(dl_client, asset_url, staged_path),
    }
}

/// Checks for a newer launcher release and stages it, distinguishing missing/building assets from up-to-date.
#[cfg(feature = "updater")]
pub fn check_and_stage_launcher_detailed_with_clients(
    api_client: &reqwest::blocking::Client,
    dl_client: &reqwest::blocking::Client,
    current_version: &str,
    asset_prefix: &str,
    repo: &str,
) -> Result<UpdateCheckOutcome, String> {
    let (target, _, _) = target_info().map_err(|e| e.to_string())?;
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    let latest_tag = fetch_latest_release_tag(api_client, repo)?;
    if !is_newer_version(&latest_tag, current_version) {
        cleanup_stale_staged_update(current_version);
        return Ok(UpdateCheckOutcome::UpToDate);
    }
    let asset = format!("{asset_prefix}-{target}{exe_ext}");
    let ready_tag = fetch_latest_release_tag_with_asset(api_client, repo, &asset).or_else(|| {
        // Direct HEAD fallback on /releases/download/<latest_tag>/<asset> in case the API list was rate-limited or lagged.
        let direct_url =
            format!("https://github.com/{repo}/releases/download/{latest_tag}/{asset}");
        dl_client
            .head(&direct_url)
            .header(reqwest::header::CACHE_CONTROL, "no-cache")
            .send()
            .ok()
            .filter(|r| r.status().is_success())
            .map(|_| latest_tag.clone())
    });
    let Some(ready_tag) = ready_tag else {
        tracing::debug!(tag = %latest_tag, %asset, "release asset not uploaded yet");
        return Ok(UpdateCheckOutcome::Building {
            tag: latest_tag,
            asset,
        });
    };
    if !is_newer_version(&ready_tag, current_version) {
        tracing::debug!(latest = %latest_tag, fallback = %ready_tag, %asset, "latest release asset not uploaded yet");
        return Ok(UpdateCheckOutcome::Building {
            tag: latest_tag,
            asset,
        });
    }
    let url = format!("https://github.com/{repo}/releases/download/{ready_tag}/{asset}");
    let need_download = !has_staged_binary_update()
        || staged_binary_update_tag().is_none_or(|staged| is_newer_version(&ready_tag, &staged));
    if need_download {
        let resp = dl_client
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(|e| format!("failed to download {url}: {e}"))?;
        let staged_path =
            stage_binary_update_from_reader(resp, 64 * 1024 * 1024, Some(&ready_tag))?;
        verify_staged_binary_for_release(dl_client, repo, &ready_tag, &asset, &staged_path)?;
    } else {
        // A binary staged by an earlier check is re-verified before
        // it is reported ready to apply (§1.4): it may have been
        // replaced or tampered with since it was staged.
        let (_, staged_path, _) = staged_update_paths()?;
        verify_staged_binary_for_release(dl_client, repo, &ready_tag, &asset, &staged_path)?;
    }
    Ok(UpdateCheckOutcome::Staged { tag: ready_tag })
}

/// Checks for a newer launcher release and stages it, falling back to earlier releases if the latest asset is unavailable.
#[cfg(feature = "updater")]
pub fn check_and_stage_launcher_with_clients(
    api_client: &reqwest::blocking::Client,
    dl_client: &reqwest::blocking::Client,
    current_version: &str,
    asset_prefix: &str,
    repo: &str,
) -> Result<Option<String>, String> {
    match check_and_stage_launcher_detailed_with_clients(
        api_client,
        dl_client,
        current_version,
        asset_prefix,
        repo,
    )? {
        UpdateCheckOutcome::Staged { tag } => Ok(Some(tag)),
        UpdateCheckOutcome::Building { .. } | UpdateCheckOutcome::UpToDate => Ok(None),
    }
}

/// Spawns a background watcher thread that periodically checks for Radon and launcher updates.
#[cfg(feature = "updater")]
pub fn spawn_launcher_update_watcher(
    cfg_path: std::path::PathBuf,
    current_version: &'static str,
    user_agent: &'static str,
    asset_prefix: &'static str,
    repo: &'static str,
    update_hint: &'static str,
    on_radon_updated: Option<Box<dyn Fn() + Send>>,
) {
    if !is_auto_update_enabled(&cfg_path) {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(60));
        let Ok(api_client) = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(15))
            .user_agent(user_agent)
            .build()
        else {
            return;
        };
        let dl_client = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(120))
            .user_agent(user_agent)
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
            if is_auto_update_radons_enabled(&cfg_path)
                && check_and_update_radons(&api_client, &dl_client, &radons_dir)
                && let Some(cb) = on_radon_updated.as_ref()
            {
                cb();
            }
            if is_auto_update_launcher_enabled(&cfg_path) {
                match check_and_stage_launcher_with_clients(
                    &api_client,
                    &dl_client,
                    current_version,
                    asset_prefix,
                    repo,
                ) {
                    Ok(Some(tag)) => {
                        if last_notified_tag.as_deref() != Some(tag.as_str()) {
                            tracing::info!(tag = %tag, "{update_hint}");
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
            std::thread::sleep(std::time::Duration::from_secs(mins.saturating_mul(60)));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("v0.3.6", "0.3.5"));
        assert!(!is_newer_version("v0.3.5", "0.3.5"));
        assert!(!is_newer_version("v0.3.4", "0.3.5"));
        assert!(is_newer_version("v1.0.0", "0.9.9"));
    }

    #[test]
    fn auto_update_setting_persists_in_properties() {
        let dir = std::env::temp_dir().join(format!("rad-autoupdate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("rad.properties");
        assert!(is_auto_update_enabled(&cfg));
        set_auto_update_setting(&cfg, false).unwrap();
        assert!(!is_auto_update_enabled(&cfg));
        set_auto_update_setting(&cfg, true).unwrap();
        assert!(is_auto_update_enabled(&cfg));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn granular_auto_update_settings_and_interval_persist() {
        let dir =
            std::env::temp_dir().join(format!("rad-autoupdate-granular-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("rad.properties");

        let custom = AutoUpdateSettings {
            enabled: true,
            interval_minutes: 15,
            launcher: false,
            versions: false,
            radons: true,
            auto_restart: true,
            max_players: 10,
            delay_secs: 120,
        };
        save_auto_update_settings(&cfg, &custom).unwrap();
        let loaded = load_auto_update_settings(&cfg);
        assert_eq!(loaded, custom);
        assert_eq!(get_auto_update_interval_minutes(&cfg), 15);
        assert!(!is_auto_update_launcher_enabled(&cfg));
        assert!(!is_auto_update_versions_enabled(&cfg));
        assert!(is_auto_update_radons_enabled(&cfg));
        assert!(is_auto_update_auto_restart_enabled(&cfg));
        assert_eq!(get_auto_update_max_players(&cfg), 10);
        assert_eq!(get_auto_update_delay_secs(&cfg), 120);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_github_repo_and_scan_radons_work() {
        assert_eq!(
            parse_github_repo("RadByte0/SampleRadon").as_deref(),
            Some("RadByte0/SampleRadon")
        );
        assert_eq!(
            parse_github_repo("https://github.com/RadByte0/SampleRadon.git").as_deref(),
            Some("RadByte0/SampleRadon")
        );
        assert_eq!(parse_github_repo("https://gitlab.com/a/b"), None);

        let dir = std::env::temp_dir().join(format!("rad-radon-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("hello.toml"),
            "id = \"hello\"\nversion = \"0.1.0\"\ngithub = \"https://github.com/RadByte0/HelloRadon\"\n",
        )
        .unwrap();
        let targets = scan_radon_github_targets(&dir);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "hello");
        assert_eq!(targets[0].version, "0.1.0");
        assert_eq!(targets[0].repo, "RadByte0/HelloRadon");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extract_tag_from_release_url_parses_redirect_targets() {
        assert_eq!(
            extract_tag_from_release_url("https://github.com/RadByte0/RadByte/releases/tag/v0.5.4")
                .as_deref(),
            Some("v0.5.4")
        );
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/RadByte0/RadByte/releases/tag/v0.5.4?foo=1#bar"
            )
            .as_deref(),
            Some("v0.5.4")
        );
        assert_eq!(
            extract_tag_from_release_url("https://github.com/RadByte0/RadByte/releases/latest"),
            None
        );
    }

    #[test]
    fn interrupted_and_oversized_downloads_preserve_existing_file_and_clean_temp() {
        struct FailingReader {
            first_chunk_sent: bool,
        }
        impl std::io::Read for FailingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.first_chunk_sent {
                    self.first_chunk_sent = true;
                    let data = b"partial-";
                    buf[..data.len()].copy_from_slice(data);
                    Ok(data.len())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "simulated connection drop",
                    ))
                }
            }
        }

        let dir = std::env::temp_dir().join(format!("rad-update-recover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("rad_version.dll");
        std::fs::write(&dest, b"known-good-binary").unwrap();

        let err = stream_reader_to_file(
            FailingReader {
                first_chunk_sent: false,
            },
            &dest,
            1024,
            false,
        )
        .unwrap_err();
        assert!(err.contains("simulated connection drop"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"known-good-binary");

        let oversized = vec![0xABu8; 256];
        let err_big =
            stream_reader_to_file(std::io::Cursor::new(oversized), &dest, 64, false).unwrap_err();
        assert_eq!(err_big, "Invalid update payload size");
        assert_eq!(std::fs::read(&dest).unwrap(), b"known-good-binary");

        let leftover: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftover, vec!["rad_version.dll"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_restart_policy_respects_player_threshold_and_delay() {
        assert!(!should_trigger_auto_restart(false, 10, 0, 999, 0));
        assert!(!should_trigger_auto_restart(true, 10, 60, 59, 0));
        assert!(should_trigger_auto_restart(true, 0, 60, 60, 0));
        assert!(!should_trigger_auto_restart(true, 0, 60, 60, 1));
        assert!(should_trigger_auto_restart(true, 10, 300, 300, 10));
        assert!(!should_trigger_auto_restart(true, 10, 300, 300, 11));
    }

    #[test]
    fn ensure_rad_backfills_auto_restart_keys() {
        let dir = std::env::temp_dir().join(format!("rad-auto-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rad_cfg = dir.join("rad.properties");
        let svc_cfg = dir.join("server.properties");
        std::fs::write(&svc_cfg, "server-port=25565\n").unwrap();
        std::fs::write(
            &rad_cfg,
            "auto-update=true\nauto-update-interval-minutes=15\n",
        )
        .unwrap();

        ensure_rad_and_migrate_legacy(&svc_cfg, &rad_cfg, &["server-port="]);

        let loaded = load_auto_update_settings(&rad_cfg);
        assert!(loaded.enabled);
        assert_eq!(loaded.interval_minutes, 15);
        assert!(loaded.auto_restart);
        assert_eq!(loaded.max_players, DEFAULT_AUTO_UPDATE_MAX_PLAYERS);
        assert_eq!(loaded.delay_secs, DEFAULT_AUTO_UPDATE_DELAY_SECS);
        let written = std::fs::read_to_string(&rad_cfg).unwrap();
        assert!(written.contains("auto-update-auto-restart=true"));
        assert!(written.contains("auto-update-max-players=0"));
        assert!(written.contains("auto-update-delay-secs=300"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_update_rollback_and_recovery_preserve_existing_binary() {
        let dir = std::env::temp_dir().join(format!("rad-update-rollback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe_path = dir.join("rad-test-bin");
        let new_path = dir.join("rad-test-bin.new");
        let tag_path = dir.join("rad-test-bin.new.tag");
        std::fs::write(&exe_path, b"known-good-v0.6.0").unwrap();

        // Staged newer binary + tag, then simulate stale version check cleanup.
        // Use a valid PE header for Windows tests; elsewhere the WASM magic is
        // accepted on every platform (see `validate_magic_header`), so the
        // fixture works on Linux and macOS alike (an ELF header is rejected on
        // macOS, which only accepts Mach-O).
        #[cfg(windows)]
        let staged_data = b"MZ\x90\x00staged-v0.6.1"; // PE header "MZ"
        #[cfg(not(windows))]
        let staged_data = b"\0asmstaged-v0.6.1"; // WASM magic, accepted everywhere
        stream_reader_to_file(
            std::io::Cursor::new(staged_data.as_slice()),
            &new_path,
            1024,
            true,
        )
        .unwrap();
        std::fs::write(&tag_path, "v0.6.1").unwrap();
        assert!(new_path.is_file());
        assert_eq!(std::fs::read(&exe_path).unwrap(), b"known-good-v0.6.0");

        // If running binary is not older than staged tag, cleanup removes stale staged files cleanly
        if !is_newer_version("v0.6.1", "0.6.1") {
            let _ = std::fs::remove_file(&new_path);
            let _ = std::fs::remove_file(&tag_path);
        }
        assert!(!new_path.exists());
        assert_eq!(std::fs::read(&exe_path).unwrap(), b"known-good-v0.6.0");

        // Attempting apply when no staged binary exists fails safely without touching anything
        if !has_staged_binary_update() {
            let err = apply_staged_binary_and_restart().unwrap_err();
            assert_eq!(err, "No staged update binary found");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rad_properties_redesign_groups_sections_preserves_comments_and_deduplicates() {
        let dir = std::env::temp_dir().join(format!("rad-props-redesign-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rad_cfg = dir.join("rad.properties");

        // 1. Fresh install writes grouped sections and comments
        save_auto_update_settings(&rad_cfg, &AutoUpdateSettings::default()).unwrap();
        upsert_rad_properties(&rad_cfg, &[("version", "26.3".to_owned())]).unwrap();
        upsert_rad_properties(
            &rad_cfg,
            &[
                ("version-protocol", "777".to_owned()),
                ("version-tag", "v0.6.2".to_owned()),
            ],
        )
        .unwrap();
        let fresh = std::fs::read_to_string(&rad_cfg).unwrap();
        assert!(fresh.contains(SECTION_GENERAL));
        assert!(fresh.contains(SECTION_COMPONENTS));
        assert!(fresh.contains(SECTION_RESTART));
        assert!(fresh.contains(SECTION_VERSION));
        assert!(fresh.contains(SECTION_METADATA));

        // 2. Existing file with user comments, unknown keys, duplicate key, and legacy minecraft-version
        std::fs::write(
            &rad_cfg,
            "# My custom header\ncustom-flag=keep-me\nminecraft-version=26.3\nauto-update=false\nauto-update=true\n",
        )
        .unwrap();
        save_auto_update_settings(&rad_cfg, &AutoUpdateSettings::default()).unwrap();
        upsert_rad_properties(&rad_cfg, &[("version", "26.3".to_owned())]).unwrap();
        // Repeat save to confirm idempotency (no duplicate keys or sections)
        save_auto_update_settings(&rad_cfg, &AutoUpdateSettings::default()).unwrap();

        let migrated = std::fs::read_to_string(&rad_cfg).unwrap();
        assert!(migrated.contains("# My custom header"));
        assert!(migrated.contains("custom-flag=keep-me"));
        assert!(!migrated.contains("minecraft-version="));
        assert_eq!(migrated.matches("version=26.3").count(), 1);
        assert_eq!(migrated.matches("auto-update=true").count(), 1);
        assert_eq!(migrated.matches(SECTION_RESTART).count(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn select_highest_semver_tag_prefers_v0_7_20_over_v0_7_18() {
        let selected = select_highest_semver_tag(["v0.7.18", "v0.7.20", "v0.7.19", "nightly"]);
        assert_eq!(selected.as_deref(), Some("v0.7.20"));
        assert!(is_newer_version("v0.7.20", "0.7.18"));
        assert!(!is_newer_version("v0.7.18", "0.7.20"));
    }

    #[cfg(feature = "updater")]
    #[test]
    fn release_has_asset_matches_standalone_binary_without_logic_libs() {
        let rel = serde_json::json!({
            "tag_name": "v0.7.24",
            "draft": false,
            "assets": [
                {"name": "rad-proxy-x86_64-unknown-linux-gnu", "size": 5_000_000},
                {"name": "rad-proxy-x86_64-pc-windows-msvc.exe", "size": 5_000_000},
                {"name": "RadBridge-v0.7.24.jar", "size": 4500}
            ]
        });
        assert!(release_has_asset(
            &rel,
            "rad-proxy-x86_64-unknown-linux-gnu"
        ));
        assert!(release_has_asset(
            &rel,
            "rad-proxy-x86_64-pc-windows-msvc.exe"
        ));
        assert!(!release_has_asset(&rel, "rad-proxy-aarch64-apple-darwin"));
    }

    #[test]
    fn canonical_rad_properties_formats_grouped_sections() {
        let settings = AutoUpdateSettings::default();
        let rendered = format_canonical_rad_properties(&settings, &[("version", "26.3")]);
        assert!(rendered.contains("[auto-update]"));
        assert!(rendered.contains("auto-update="));
        assert!(rendered.contains("[launcher]"));
        assert!(rendered.contains("version=26.3"));
    }

    #[test]
    fn pending_asset_tracker_handles_ready_404_wait_and_later_appearance() {
        let mut tracker = PendingAssetTracker::new(2, 30, 120);

        // 1. Asset already present -> immediate apply
        assert_eq!(
            tracker.on_outcome(UpdateCheckOutcome::Staged {
                tag: "v0.12.2".into()
            }),
            AssetWaitDecision::ReadyToApply {
                tag: "v0.12.2".into()
            }
        );

        // 2. Asset 404 -> waiting state with backoff, then GiveUp after max_attempts
        assert_eq!(
            tracker.on_outcome(UpdateCheckOutcome::Building {
                tag: "v0.12.3".into(),
                asset: "rad-proxy-x86_64-unknown-linux-gnu".into(),
            }),
            AssetWaitDecision::WaitingForAsset {
                tag: "v0.12.3".into(),
                asset: "rad-proxy-x86_64-unknown-linux-gnu".into(),
                attempt: 1,
                next_retry_secs: 30,
            }
        );
        assert_eq!(
            tracker.on_outcome(UpdateCheckOutcome::Building {
                tag: "v0.12.3".into(),
                asset: "rad-proxy-x86_64-unknown-linux-gnu".into(),
            }),
            AssetWaitDecision::WaitingForAsset {
                tag: "v0.12.3".into(),
                asset: "rad-proxy-x86_64-unknown-linux-gnu".into(),
                attempt: 2,
                next_retry_secs: 60,
            }
        );

        // 3. Asset appears on later check -> ReadyToApply
        assert_eq!(
            tracker.on_outcome(UpdateCheckOutcome::Staged {
                tag: "v0.12.3".into()
            }),
            AssetWaitDecision::ReadyToApply {
                tag: "v0.12.3".into()
            }
        );
    }

    #[test]
    fn should_update_to_tag_rejects_downgrade_equal_and_unparsable_latest() {
        assert!(should_update_to_tag("v0.7.18", "v0.7.20"));
        assert!(!should_update_to_tag("v0.7.20", "v0.7.20")); // equal: no-op
        assert!(!should_update_to_tag("v0.7.20", "v0.7.18")); // downgrade: no-op
        assert!(!should_update_to_tag("v0.7.20", "nightly")); // unparsable latest
        assert!(!should_update_to_tag("", "nightly"));
        // No recorded current tag (first install): allowed only when
        // the latest tag parses.
        assert!(should_update_to_tag("", "v0.7.20"));
        assert!(should_update_to_tag("unknown", "v0.7.20"));
    }

    #[test]
    fn staged_tag_gate_rejects_downgrade_and_equal() {
        // Anti-downgrade gate used by `verify_pre_staged_update`
        // (pure form; the caller passes `env!("CARGO_PKG_VERSION")`).
        assert!(staged_tag_is_newer("v0.7.20", "0.7.18"));
        assert!(!staged_tag_is_newer("v0.7.18", "0.7.20")); // downgrade
        assert!(!staged_tag_is_newer("v0.7.20", "0.7.20")); // equal
        assert!(!staged_tag_is_newer("nightly", "0.7.20")); // unparsable
        assert!(!staged_tag_is_newer("v0.0.1", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn magic_header_accepts_wasm_rejects_garbage_and_short() {
        // Wasm is accepted on every platform (Radon staging shares
        // `stream_reader_to_file` with native binaries).
        assert!(validate_magic_header(b"\0asm\x01\0\0\0"));
        assert!(!validate_magic_header(b"XXXX"));
        assert!(!validate_magic_header(b"\0as"));
        assert!(!validate_magic_header(b""));
        assert!(!validate_magic_header(b"MZ"));
    }

    #[test]
    fn file_magic_header_and_streaming_reject_short_and_garbage() {
        let dir = std::env::temp_dir().join(format!("rad-magic-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // `<4`-byte file: clean error, no panic.
        let tiny = dir.join("tiny.bin");
        std::fs::write(&tiny, b"MZ").unwrap();
        let err = validate_file_magic_header(&tiny).unwrap_err();
        assert!(err.contains("<4 bytes"), "{err}");

        // Wasm payload stages fine through the shared helper.
        let wasm_dest = dir.join("radon.download");
        let wasm = b"\0asm\x01\0\0\0wasm-payload";
        let (size, _sha) = stream_reader_to_file(
            std::io::Cursor::new(wasm.as_slice()),
            &wasm_dest,
            1024,
            false,
        )
        .unwrap();
        assert_eq!(size, wasm.len() as u64);
        assert_eq!(std::fs::read(&wasm_dest).unwrap(), wasm);

        // Garbage magic is rejected and the staged dest is removed.
        let garbage_dest = dir.join("garbage.bin");
        let err = stream_reader_to_file(
            std::io::Cursor::new(b"XXXXgarbage-payload".as_slice()),
            &garbage_dest,
            1024,
            false,
        )
        .unwrap_err();
        assert!(err.contains("invalid magic header"), "{err}");
        assert!(!garbage_dest.exists());

        // `<4`-byte streamed payload errors cleanly, dest removed.
        let tiny_dest = dir.join("tiny-stream.bin");
        let err = stream_reader_to_file(
            std::io::Cursor::new(b"MZ".as_slice()),
            &tiny_dest,
            1024,
            false,
        )
        .unwrap_err();
        assert!(err.contains("<4 bytes"), "{err}");
        assert!(!tiny_dest.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn radon_id_traversal_is_rejected() {
        assert!(is_valid_radon_id("hello"));
        assert!(is_valid_radon_id("hello-world_1"));
        assert!(!is_valid_radon_id(""));
        assert!(!is_valid_radon_id("../../x"));
        assert!(!is_valid_radon_id("a/b"));
        assert!(!is_valid_radon_id("a\\b"));
        assert!(!is_valid_radon_id("a.b"));

        let dir = std::env::temp_dir().join(format!("rad-radon-traversal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("evil.toml"),
            "id = \"../../evil\"\nversion = \"0.1.0\"\ngithub = \"https://github.com/RadByte0/EvilRadon\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("good.toml"),
            "id = \"good\"\nversion = \"0.1.0\"\ngithub = \"https://github.com/RadByte0/GoodRadon\"\n",
        )
        .unwrap();
        let targets = scan_radon_github_targets(&dir);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "good");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Serves a single canned HTTP response (status + body) for one request.
    #[cfg(feature = "updater")]
    fn serve_once(status: &str, body: &str) -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_owned();
        let body = body.to_owned();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}/asset")
    }

    #[cfg(feature = "updater")]
    #[test]
    fn missing_sidecar_is_hard_failure_and_discards_staged_file() {
        let dir = std::env::temp_dir().join(format!("rad-sidecar-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let staged = dir.join("asset.new");
        std::fs::write(&staged, b"downloaded-bytes").unwrap();
        let client = reqwest::blocking::Client::new();
        let url = serve_once("404 Not Found", "not found");
        let err = verify_staged_binary_checksum(&client, &url, &staged).unwrap_err();
        assert!(err.contains("refusing to apply"), "{err}");
        assert!(!staged.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "updater")]
    #[test]
    fn unparsable_sidecar_is_hard_failure_and_discards_staged_file() {
        let dir = std::env::temp_dir().join(format!("rad-sidecar-garbage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let staged = dir.join("asset.new");
        std::fs::write(&staged, b"downloaded-bytes").unwrap();
        let client = reqwest::blocking::Client::new();
        let url = serve_once("200 OK", "not-a-hash");
        let err = verify_staged_binary_checksum(&client, &url, &staged).unwrap_err();
        assert!(err.contains("no usable sha256 sidecar"), "{err}");
        assert!(!staged.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "updater")]
    #[test]
    fn tampered_staged_file_fails_verification() {
        use sha2::{Digest, Sha256};
        let dir = std::env::temp_dir().join(format!("rad-sidecar-tamper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let staged = dir.join("asset.new");
        let good_bytes = b"good-bytes";
        std::fs::write(&staged, b"tampered-bytes").unwrap();
        let good_hash = Sha256::digest(good_bytes)
            .iter()
            .fold(String::new(), |mut acc, b| {
                use std::fmt::Write;
                let _ = write!(acc, "{b:02x}");
                acc
            });
        let client = reqwest::blocking::Client::new();
        let url = serve_once("200 OK", &format!("{good_hash}  asset"));
        let err = verify_staged_binary_checksum(&client, &url, &staged).unwrap_err();
        assert!(err.contains("sha256 mismatch"), "{err}");
        assert!(!staged.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "updater")]
    #[test]
    fn valid_sidecar_verifies_and_keeps_staged_file() {
        use sha2::{Digest, Sha256};
        let dir = std::env::temp_dir().join(format!("rad-sidecar-valid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let staged = dir.join("asset.new");
        let bytes = b"exact-downloaded-bytes";
        std::fs::write(&staged, bytes).unwrap();
        let hash = Sha256::digest(bytes)
            .iter()
            .fold(String::new(), |mut acc, b| {
                use std::fmt::Write;
                let _ = write!(acc, "{b:02x}");
                acc
            });
        let client = reqwest::blocking::Client::new();
        let url = serve_once("200 OK", &format!("{hash}  asset"));
        verify_staged_binary_checksum(&client, &url, &staged).unwrap();
        assert!(staged.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "updater")]
    #[test]
    fn sidecar_capped_read_rejects_oversize() {
        // Pure helper: exactly at cap is fine, cap+1 is refused.
        let at_cap = vec![b'a'; MAX_SIDECAR_BYTES as usize];
        assert!(read_sidecar_text_capped(std::io::Cursor::new(at_cap)).is_ok());
        let over_cap = vec![b'a'; MAX_SIDECAR_BYTES as usize + 1];
        let err = read_sidecar_text_capped(std::io::Cursor::new(over_cap)).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
        // A normal short sidecar reads fine char-for-char.
        let text =
            read_sidecar_text_capped(std::io::Cursor::new(b"abc123  asset\n".as_slice())).unwrap();
        assert_eq!(text, "abc123  asset\n");
    }

    #[cfg(feature = "updater")]
    #[test]
    fn oversized_sidecar_is_hard_failure_and_discards_staged_file() {
        let dir = std::env::temp_dir().join(format!("rad-sidecar-oversize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let staged = dir.join("asset.new");
        std::fs::write(&staged, b"downloaded-bytes").unwrap();
        let client = reqwest::blocking::Client::new();
        let huge_body = "a".repeat(MAX_SIDECAR_BYTES as usize + 4096);
        let url = serve_once("200 OK", &huge_body);
        let err = verify_staged_binary_checksum(&client, &url, &staged).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
        assert!(err.contains("refusing to apply"), "{err}");
        assert!(!staged.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(feature = "updater")]
    #[test]
    fn manifest_required_boundary_is_0_17_1_and_unparsable_tags_fail_closed() {
        assert!(!manifest_required("v0.16.18"));
        assert!(!manifest_required("v0.17.0"));
        assert!(manifest_required("v0.17.1"));
        assert!(manifest_required("v0.18.0"));
        // Unparsable tags are treated as new releases (manifest required).
        assert!(manifest_required("nightly-2026-12-13"));
        assert!(manifest_required(""));
        assert_eq!(manifest_filename_for_tag("v0.17.1"), "SHA256SUMS");
        assert_eq!(manifest_filename_for_tag("v0.17.2"), "SHA256S");
        assert_eq!(manifest_filename_for_tag("v0.18.0"), "SHA256S");
        assert_eq!(manifest_filename_for_tag("nightly-2026-12-13"), "SHA256S");
    }

    #[cfg(feature = "updater")]
    #[test]
    fn parse_sha256sums_rejects_duplicates_traversal_and_malformed_lines() {
        let h = "a".repeat(64);
        let h2 = "b".repeat(64);
        // Valid text/binary markers and multiple entries.
        let parsed = parse_sha256sums(&format!(
            "{h}  rad-proxy-x86_64-pc-windows-msvc.exe\n{h2} *rad-server\n"
        ))
        .unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            hex32_to_string(&parsed["rad-proxy-x86_64-pc-windows-msvc.exe"]),
            h
        );
        // Duplicate filename.
        let dup = parse_sha256sums(&format!("{h}  asset\n{h2}  asset\n")).unwrap_err();
        assert!(dup.contains("duplicate"), "{dup}");
        // Path traversal / separators in names.
        for bad in ["../evil", "a/b", "a\\b", "..", "with..dots"] {
            let err = parse_sha256sums(&format!("{h}  {bad}\n")).unwrap_err();
            assert!(err.contains("unsafe"), "{err}");
        }
        // Malformed lines: short, bad hex, bad separator, empty, comment, empty manifest.
        for bad in [
            format!("{h} asset\n"),
            format!("{}\n", "z".repeat(64)),
            format!("{h}    asset\n"),
            "\n".to_owned(),
            "# comment\n".to_owned(),
            String::new(),
        ] {
            assert!(parse_sha256sums(&bad).is_err(), "should reject {bad:?}");
        }
    }

    #[cfg(feature = "updater")]
    #[test]
    fn sha256sums_capped_read_rejects_oversize() {
        let at_cap = vec![b'a'; MAX_SHA256SUMS_BYTES as usize];
        assert!(
            read_bytes_capped(
                std::io::Cursor::new(at_cap),
                MAX_SHA256SUMS_BYTES,
                "SHA256SUMS manifest"
            )
            .is_ok()
        );
        let over_cap = vec![b'a'; MAX_SHA256SUMS_BYTES as usize + 1];
        let err = read_bytes_capped(
            std::io::Cursor::new(over_cap),
            MAX_SHA256SUMS_BYTES,
            "SHA256SUMS manifest",
        )
        .unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn release_signature_verification_accepts_valid_and_rejects_tampering() {
        use ed25519_dalek::Signer as _;
        // Deterministic fixed-seed test keypair (never a real key).
        let seed = [7u8; 32];
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);
        let public_key = signing_key.verifying_key().to_bytes();
        let manifest = b"<64hex>  rad-proxy-x86_64-unknown-linux-gnu\n";
        let signature = signing_key.sign(manifest).to_bytes();

        // Valid signature over the manifest verifies.
        assert!(verify_release_signature(manifest, &signature, public_key).is_ok());

        // Flipped byte in the manifest fails.
        let mut tampered_manifest = manifest.to_vec();
        tampered_manifest[0] ^= 0xFF;
        assert!(verify_release_signature(&tampered_manifest, &signature, public_key).is_err());

        // Flipped byte in the signature fails.
        let mut tampered_signature = signature;
        tampered_signature[0] ^= 0xFF;
        assert!(verify_release_signature(manifest, &tampered_signature, public_key).is_err());

        // Signature from a different key fails under this public key.
        let other_seed = [9u8; 32];
        let other_key = ed25519_dalek::SigningKey::from_bytes(&other_seed);
        let other_signature = other_key.sign(manifest).to_bytes();
        assert!(verify_release_signature(manifest, &other_signature, public_key).is_err());
        // And this signature fails under the other public key.
        let other_public = other_key.verifying_key().to_bytes();
        assert!(verify_release_signature(manifest, &signature, other_public).is_err());

        // Wrong-length signatures are rejected.
        assert!(verify_release_signature(manifest, &signature[..63], public_key).is_err());
        assert!(verify_release_signature(manifest, &[], public_key).is_err());
        let mut long_signature = signature.to_vec();
        long_signature.push(0);
        assert!(verify_release_signature(manifest, &long_signature, public_key).is_err());
    }

    #[cfg(feature = "updater")]
    #[test]
    fn release_signature_capped_read_rejects_oversize() {
        let at_cap = vec![0u8; MAX_RELEASE_SIGNATURE_BYTES as usize];
        assert!(read_release_signature_capped(std::io::Cursor::new(at_cap)).is_ok());
        let over_cap = vec![0u8; MAX_RELEASE_SIGNATURE_BYTES as usize + 1];
        let err = read_release_signature_capped(std::io::Cursor::new(over_cap)).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
    }

    #[cfg(feature = "updater")]
    #[test]
    fn manifest_verification_is_fail_closed_and_keeps_valid_staged_file() {
        use sha2::{Digest, Sha256};
        fn hash_hex(bytes: &[u8]) -> String {
            Sha256::digest(bytes)
                .iter()
                .fold(String::new(), |mut acc, b| {
                    use std::fmt::Write;
                    let _ = write!(acc, "{b:02x}");
                    acc
                })
        }
        let dir = std::env::temp_dir().join(format!("rad-sums-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let staged = dir.join("asset.new");
        let bytes = b"exact-downloaded-bytes";
        std::fs::write(&staged, bytes).unwrap();

        // Missing manifest (404) and oversized manifest discard the staged file.
        {
            let client = reqwest::blocking::Client::new();
            let url = serve_once("404 Not Found", "nope");
            let err = verify_staged_binary_sha256sums_url(&client, &url, "rad-proxy", &staged)
                .unwrap_err();
            assert!(err.contains("failed to fetch"), "{err}");
            assert!(!staged.exists());
        }
        std::fs::write(&staged, bytes).unwrap();
        {
            let client = reqwest::blocking::Client::new();
            let url = serve_once("200 OK", &"a".repeat(MAX_SHA256SUMS_BYTES as usize + 1));
            let err = verify_staged_binary_sha256sums_url(&client, &url, "rad-proxy", &staged)
                .unwrap_err();
            assert!(err.contains("exceeds"), "{err}");
            assert!(!staged.exists());
        }
        std::fs::write(&staged, bytes).unwrap();
        // Manifest present but no line for the requested asset.
        {
            let client = reqwest::blocking::Client::new();
            let url = serve_once("200 OK", &format!("{}  other-asset\n", hash_hex(bytes)));
            let err = verify_staged_binary_sha256sums_url(&client, &url, "rad-proxy", &staged)
                .unwrap_err();
            assert!(err.contains("no SHA256SUMS entry"), "{err}");
            assert!(!staged.exists());
        }
        std::fs::write(&staged, bytes).unwrap();
        // Manifest has a tampered (wrong) hash for the asset.
        {
            let client = reqwest::blocking::Client::new();
            let url = serve_once("200 OK", &format!("{}  rad-proxy\n", "c".repeat(64)));
            let err = verify_staged_binary_sha256sums_url(&client, &url, "rad-proxy", &staged)
                .unwrap_err();
            assert!(err.contains("mismatch"), "{err}");
            assert!(!staged.exists());
        }
        std::fs::write(&staged, bytes).unwrap();
        // Correct manifest line: staged file is kept and verified.
        {
            let client = reqwest::blocking::Client::new();
            let url = serve_once("200 OK", &format!("{}  rad-proxy\n", hash_hex(bytes)));
            verify_staged_binary_sha256sums_url(&client, &url, "rad-proxy", &staged).unwrap();
            assert!(staged.is_file());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn is_console_update_command_matches_update_and_launcher_prefixes() {
        assert!(is_console_update_command("update", "rs"));
        assert!(is_console_update_command("/update", "rs"));
        assert!(is_console_update_command("rs update", "rs"));
        assert!(is_console_update_command("  RS   UPDATE ", "rs"));
        assert!(is_console_update_command("/rs update", "rs"));
        assert!(is_console_update_command("rl update", "rl"));
        assert!(!is_console_update_command("say update", "rs"));
        assert!(!is_console_update_command("rs status", "rs"));
        assert!(!is_console_update_command("", "rs"));
    }
}
