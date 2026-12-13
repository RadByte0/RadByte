//! Unified launcher primitives shared across `RadServer`, `RadProxy`, `RadLimbo`, and `RadTools`.

use std::ffi::OsString;
use std::path::PathBuf;

/// Identifies which RadByte launcher executable is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherKind {
    /// `RadServer` (`rs` prefix).
    Server,
    /// `RadProxy` (`rp` prefix).
    Proxy,
    /// `RadLimbo` (`rl` prefix).
    Limbo,
    /// `RadTools` (`rt` prefix).
    Tools,
}

impl LauncherKind {
    /// Returns the short console command prefix (`rs`, `rp`, `rl`, or `rt`).
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Server => "rs",
            Self::Proxy => "rp",
            Self::Limbo => "rl",
            Self::Tools => "rt",
        }
    }

    /// Returns the display name of the launcher.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Server => "RadServer",
            Self::Proxy => "RadProxy",
            Self::Limbo => "RadLimbo",
            Self::Tools => "RadTools",
        }
    }

    /// Returns the per-binary console commands appended after the shared hint.
    #[must_use]
    pub const fn console_hint_extras(self) -> &'static [&'static str] {
        match self {
            Self::Server => &["op"],
            Self::Proxy | Self::Limbo => &["reload"],
            Self::Tools => &[],
        }
    }
}

/// Standardized console commands intercepted before forwarding to version libraries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherConsoleCommand {
    /// `update` or `<prefix> update`.
    Update,
    /// `version` or `<prefix> version`.
    Version,
    /// `stop`, `end`, or `exit`.
    Stop,
    /// `help` or `<prefix> help`.
    Help,
    /// `tps`, `mspt`, `status`, or `<prefix> tps|mspt|status`.
    Tps,
    /// `save-all`, `save`, or `rs save-all|save`.
    SaveAll,
}

/// Parses a console input line into a standardized launcher command, if matched.
#[must_use]
pub fn parse_launcher_console_command(
    kind: LauncherKind,
    line: &str,
) -> Option<LauncherConsoleCommand> {
    let trimmed = line.trim().strip_prefix('/').unwrap_or(line.trim()).trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let prefix = kind.prefix();
    match lower.as_str() {
        "update" => Some(LauncherConsoleCommand::Update),
        "version" => Some(LauncherConsoleCommand::Version),
        "stop" | "end" | "exit" => Some(LauncherConsoleCommand::Stop),
        "help" => Some(LauncherConsoleCommand::Help),
        "tps" | "mspt" | "status" => Some(LauncherConsoleCommand::Tps),
        "save-all" | "save" => Some(LauncherConsoleCommand::SaveAll),
        _ => {
            let mut parts = lower.split_whitespace();
            let first = parts.next()?;
            let second = parts.next()?;
            if parts.next().is_some() || first != prefix {
                return None;
            }
            match second {
                "update" => Some(LauncherConsoleCommand::Update),
                "version" => Some(LauncherConsoleCommand::Version),
                "help" => Some(LauncherConsoleCommand::Help),
                "tps" | "mspt" | "status" => Some(LauncherConsoleCommand::Tps),
                "save-all" | "save" if kind == LauncherKind::Server => {
                    Some(LauncherConsoleCommand::SaveAll)
                }
                _ => None,
            }
        }
    }
}

/// Unified CLI flags supported by `RadServer`, `RadProxy`, `RadLimbo`, and `RadTools`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LauncherCliArgs {
    /// `--nogui`
    pub nogui: bool,
    /// `--config <path>`
    pub config: Option<PathBuf>,
    /// `--version` or `-V`
    pub version: bool,
    /// `--help` or `-h`
    pub help: bool,
    /// `--check-update`
    pub check_update: bool,
    /// `--no-auto-update`
    pub no_auto_update: bool,
    /// `--local <dir>`
    pub local_dir: Option<PathBuf>,
}

/// Parses standardized CLI flags from an iterator of OS arguments (excluding `argv[0]`).
pub fn parse_launcher_cli_args<I, S>(args: I) -> LauncherCliArgs
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut parsed = LauncherCliArgs::default();
    let mut iter = args.into_iter().map(Into::into);
    while let Some(arg) = iter.next() {
        match arg.to_string_lossy().as_ref() {
            "--nogui" => parsed.nogui = true,
            "-V" | "--version" => parsed.version = true,
            "-h" | "--help" => parsed.help = true,
            "--check-update" => parsed.check_update = true,
            "--no-auto-update" => parsed.no_auto_update = true,
            "--config" => {
                if let Some(val) = iter.next() {
                    parsed.config = Some(PathBuf::from(val));
                }
            }
            "--local" => {
                if let Some(val) = iter.next() {
                    parsed.local_dir = Some(PathBuf::from(val));
                }
            }
            _ => {}
        }
    }
    parsed
}

/// Formats the one-line `[Name] vX.Y.Z` label shared by every RadByte executable.
#[must_use]
pub fn format_version_line(kind: LauncherKind, crate_version: &str) -> String {
    format!("[{}] v{}", kind.display_name(), crate_version)
}

/// Formats the standardized startup metadata log line (version label plus bind/config/protocol details).
#[must_use]
pub fn format_startup_metadata(
    kind: LauncherKind,
    crate_version: &str,
    bind_addr: &str,
    config_version: u32,
    mc_info: &str,
) -> String {
    format!(
        "{} | bind={} | config_version={} | {}",
        format_version_line(kind, crate_version),
        bind_addr,
        config_version,
        mc_info
    )
}

/// Formats the standardized readiness line.
#[must_use]
pub fn format_ready_line(elapsed_secs: f64) -> String {
    format!("Done ({elapsed_secs:.2}s)! For help, type \"help\"")
}

/// Formats a lightweight status summary for `RadProxy` / `RadLimbo` (`status` / `rp status` / `rl status`).
#[must_use]
pub fn format_launcher_status(
    kind: LauncherKind,
    active_sessions: usize,
    uptime_secs: u64,
) -> String {
    format!(
        "[{}] status: sessions={} | uptime={}s",
        kind.display_name(),
        active_sessions,
        uptime_secs
    )
}

/// Console commands advertised in the TUI hint bar by every RadByte launcher.
pub const SHARED_CONSOLE_HINT: &str = "help, status, stop";

/// Console commands supported by every RadByte launcher, in `help` display order.
pub const SHARED_CONSOLE_COMMANDS: &[&str] =
    &["help", "version", "update", "tps/mspt/status", "stop"];

/// Formats the TUI hint bar: the shared commands first, then [`LauncherKind::console_hint_extras`].
#[must_use]
pub fn format_console_hint(kind: LauncherKind) -> String {
    let extras = kind.console_hint_extras();
    if extras.is_empty() {
        SHARED_CONSOLE_HINT.to_owned()
    } else {
        format!("{SHARED_CONSOLE_HINT}, {}", extras.join(", "))
    }
}

/// Formats the `help` console output: shared commands first (`save-all` on the server),
/// then per-binary `extras` in the same order for every launcher.
#[must_use]
pub fn format_console_help(kind: LauncherKind, extras: &[&str]) -> String {
    let mut commands: Vec<&str> = SHARED_CONSOLE_COMMANDS.to_vec();
    if kind == LauncherKind::Server {
        commands.push("save-all");
    }
    commands.extend_from_slice(extras);
    format!("commands: {}", commands.join(", "))
}

/// Formats the console notice emitted when an update check starts.
#[must_use]
pub fn format_update_checking(component: &str, current_version: &str) -> String {
    format!("Checking for {component} updates (current: v{current_version})...")
}

/// Formats the console notice emitted when a newer release was found and is being applied.
#[must_use]
pub fn format_update_found(component: &str, tag: &str) -> String {
    format!("Found {component} {tag} - applying update...")
}

/// Formats the console notice emitted when a release exists but its binary asset is still building.
#[must_use]
pub fn format_update_building(component: &str, tag: &str, asset: &str) -> String {
    format!(
        "New {component} version {tag} is available, but release asset '{asset}' is still building in CI - retry shortly."
    )
}

/// Formats the console notice emitted when the running version is already the latest.
#[must_use]
pub fn format_update_up_to_date(component: &str, current_version: &str) -> String {
    format!("{component} is already up to date (v{current_version})")
}

/// Formats the console warning emitted when an update check or download fails.
#[must_use]
pub fn format_update_failed(component: &str, error: &str) -> String {
    format!("failed to check or download {component} update: {error}")
}

/// Formats the console notice emitted right before restarting to apply a staged update.
#[must_use]
pub fn format_update_applying(component: &str) -> String {
    format!("Applying {component} update and restarting...")
}

/// Formats the player-facing chat notice sent while a seamless update is applied.
#[must_use]
pub fn format_update_chat(component: &str, tag: &str) -> String {
    format!("§a[{component}] Updating to {tag} seamlessly...")
}

/// Migrates an older `config_version < 3` TOML config string to `config_version = 3`
/// while preserving existing user settings. Returns `(updated_toml, changed)`.
#[must_use]
pub fn migrate_toml_to_v3(raw: &str, default_header: &str) -> (String, bool) {
    let mut has_v3 = false;
    let mut replaced = false;
    let mut out = String::with_capacity(raw.len() + 64);

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("config_version") && trimmed.contains('=') {
            if trimmed == "config_version = 3" {
                has_v3 = true;
                out.push_str(line);
            } else {
                out.push_str("config_version = 3");
                replaced = true;
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }

    if !has_v3 && !replaced {
        let mut prefixed = String::with_capacity(default_header.len() + out.len() + 32);
        if !default_header.is_empty() {
            prefixed.push_str(default_header.trim_end());
            prefixed.push('\n');
        }
        prefixed.push_str("config_version = 3\n");
        prefixed.push_str(&out);
        return (prefixed, true);
    }

    (out, replaced)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_command_parser_supports_all_launcher_prefixes() {
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Server, "rs update"),
            Some(LauncherConsoleCommand::Update)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Proxy, "/RP UPDATE"),
            Some(LauncherConsoleCommand::Update)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Limbo, "rl version"),
            Some(LauncherConsoleCommand::Version)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Server, "rp update"),
            None
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Proxy, "stop"),
            Some(LauncherConsoleCommand::Stop)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Limbo, "rl help"),
            Some(LauncherConsoleCommand::Help)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Server, "rs tps"),
            Some(LauncherConsoleCommand::Tps)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Proxy, "rp status"),
            Some(LauncherConsoleCommand::Tps)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Limbo, "rl status"),
            Some(LauncherConsoleCommand::Tps)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Server, "save-all"),
            Some(LauncherConsoleCommand::SaveAll)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Server, "rs save-all"),
            Some(LauncherConsoleCommand::SaveAll)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Proxy, "rp save-all"),
            None
        );
    }

    #[test]
    fn cli_args_parser_handles_all_standard_flags() {
        let parsed = parse_launcher_cli_args([
            "--nogui",
            "--config",
            "proxy.toml",
            "--no-auto-update",
            "--local",
            "./versions",
        ]);
        assert!(parsed.nogui);
        assert_eq!(parsed.config, Some(PathBuf::from("proxy.toml")));
        assert!(parsed.no_auto_update);
        assert_eq!(parsed.local_dir, Some(PathBuf::from("./versions")));
        assert!(!parsed.version);
        assert!(!parsed.help);
        assert!(!parsed.check_update);
    }

    #[test]
    fn cli_args_parser_accepts_short_version_and_help_flags() {
        let parsed = parse_launcher_cli_args(["-V", "-h"]);
        assert!(parsed.version);
        assert!(parsed.help);

        let long = parse_launcher_cli_args(["--version", "--help"]);
        assert!(long.version);
        assert!(long.help);
    }

    #[test]
    fn version_line_is_consistent_for_every_launcher_kind() {
        for kind in [
            LauncherKind::Server,
            LauncherKind::Proxy,
            LauncherKind::Limbo,
            LauncherKind::Tools,
        ] {
            assert_eq!(
                format_version_line(kind, "0.16.0"),
                format!("[{}] v0.16.0", kind.display_name())
            );
        }
        assert_eq!(
            format_version_line(LauncherKind::Tools, "0.16.0"),
            "[RadTools] v0.16.0"
        );
    }

    #[test]
    fn startup_metadata_starts_with_the_shared_version_line() {
        let metadata = format_startup_metadata(
            LauncherKind::Proxy,
            "0.16.0",
            "0.0.0.0:25565",
            3,
            "multi-version",
        );
        assert!(metadata.starts_with(&format_version_line(LauncherKind::Proxy, "0.16.0")));
        assert!(metadata.contains("bind=0.0.0.0:25565"));
        assert!(metadata.contains("config_version=3"));
        assert!(metadata.ends_with("multi-version"));
    }

    #[test]
    fn console_hint_shares_the_core_and_appends_per_binary_extras() {
        for kind in [
            LauncherKind::Server,
            LauncherKind::Proxy,
            LauncherKind::Limbo,
        ] {
            let hint = format_console_hint(kind);
            assert!(hint.starts_with(SHARED_CONSOLE_HINT));
            for extra in kind.console_hint_extras() {
                assert!(hint.ends_with(extra));
            }
        }
        assert_eq!(
            format_console_hint(LauncherKind::Tools),
            SHARED_CONSOLE_HINT
        );
    }

    #[test]
    fn console_help_lists_shared_commands_and_server_save_all() {
        let server_help = format_console_help(LauncherKind::Server, &["op"]);
        for command in SHARED_CONSOLE_COMMANDS {
            assert!(server_help.contains(command), "missing {command}");
        }
        assert!(server_help.contains("save-all"));
        assert!(server_help.contains("op"));

        let proxy_help = format_console_help(LauncherKind::Proxy, &["reload"]);
        for command in SHARED_CONSOLE_COMMANDS {
            assert!(proxy_help.contains(command), "missing {command}");
        }
        assert!(proxy_help.contains("reload"));
        assert!(!proxy_help.contains("save-all"));

        let tools_help = format_console_help(LauncherKind::Tools, &[]);
        assert!(!tools_help.contains("save-all"));
    }

    #[test]
    fn update_messages_use_one_template_per_event() {
        assert_eq!(
            format_update_checking("RadProxy", "0.16.0"),
            "Checking for RadProxy updates (current: v0.16.0)..."
        );
        assert_eq!(
            format_update_found("RadLimbo", "v0.17.0"),
            "Found RadLimbo v0.17.0 - applying update..."
        );
        assert_eq!(
            format_update_building(
                "RadServer",
                "v0.17.0",
                "rad-server-x86_64-pc-windows-msvc.exe"
            ),
            "New RadServer version v0.17.0 is available, but release asset 'rad-server-x86_64-pc-windows-msvc.exe' is still building in CI - retry shortly."
        );
        assert_eq!(
            format_update_up_to_date("RadProxy", "0.16.0"),
            "RadProxy is already up to date (v0.16.0)"
        );
        assert_eq!(
            format_update_failed("RadLimbo", "timeout"),
            "failed to check or download RadLimbo update: timeout"
        );
        assert_eq!(
            format_update_applying("RadLimbo"),
            "Applying RadLimbo update and restarting..."
        );
        assert_eq!(
            format_update_chat("RadProxy", "v0.17.0"),
            "§a[RadProxy] Updating to v0.17.0 seamlessly..."
        );
    }

    #[test]
    fn tools_console_prefix_parses_and_rejects_other_launcher_prefixes() {
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Tools, "rt version"),
            Some(LauncherConsoleCommand::Version)
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Tools, "rs version"),
            None
        );
        assert_eq!(
            parse_launcher_console_command(LauncherKind::Tools, "rt save-all"),
            None
        );
        assert_eq!(LauncherKind::Tools.prefix(), "rt");
    }

    #[test]
    fn migrate_toml_to_v3_upgrades_older_configs_and_preserves_values() {
        let old_proxy = "config_version = 1\nbind = \"0.0.0.0:25565\"\n";
        let (migrated, changed) = migrate_toml_to_v3(old_proxy, "# RadProxy");
        assert!(changed);
        assert!(migrated.contains("config_version = 3"));
        assert!(migrated.contains("bind = \"0.0.0.0:25565\""));

        let v3_limbo = "config_version = 3\nbind = \"0.0.0.0:25566\"\n";
        let (unchanged, changed2) = migrate_toml_to_v3(v3_limbo, "# RadLimbo");
        assert!(!changed2);
        assert!(unchanged.contains("config_version = 3"));
    }
}
