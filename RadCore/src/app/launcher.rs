//! Unified launcher primitives shared across `RadServer`, `RadProxy`, and `RadLimbo`.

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
}

impl LauncherKind {
    /// Returns the short console command prefix (`rs`, `rp`, or `rl`).
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Server => "rs",
            Self::Proxy => "rp",
            Self::Limbo => "rl",
        }
    }

    /// Returns the display name of the launcher.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Server => "RadServer",
            Self::Proxy => "RadProxy",
            Self::Limbo => "RadLimbo",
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

/// Unified CLI flags supported by `RadServer`, `RadProxy`, and `RadLimbo`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LauncherCliArgs {
    /// `--nogui`
    pub nogui: bool,
    /// `--config <path>`
    pub config: Option<PathBuf>,
    /// `--version`
    pub version: bool,
    /// `--check-update`
    pub check_update: bool,
    /// `--no-auto-update`
    pub no_auto_update: bool,
    /// `--local <dir>`
    pub local_dir: Option<PathBuf>,
}

/// Parses standardized CLI flags from an iterator of OS arguments (excluding argv[0]).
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
            "--version" => parsed.version = true,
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

/// Formats the standardized startup metadata log line.
#[must_use]
pub fn format_startup_metadata(
    kind: LauncherKind,
    crate_version: &str,
    bind_addr: &str,
    config_version: u32,
    mc_info: &str,
) -> String {
    format!(
        "[{}] v{} | bind={} | config_version={} | {}",
        kind.display_name(),
        crate_version,
        bind_addr,
        config_version,
        mc_info
    )
}

/// Formats the standardized readiness line.
#[must_use]
pub fn format_ready_line(elapsed_secs: f64) -> String {
    format!("Done ({elapsed_secs:.3}s)! For help, type \"help\"")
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
        assert!(!parsed.check_update);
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
