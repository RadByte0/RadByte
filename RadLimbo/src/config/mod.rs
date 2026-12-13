//! Configuration (`rad.properties`) for `RadLimbo`.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Current `rad.properties` schema version for `RadLimbo`.
pub const LIMBO_CONFIG_VERSION: u32 = 1;

/// Forwarding mode expected from the upstream proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LimboForwardingMode {
    /// Direct connections (no proxy forwarding verification).
    #[default]
    None,
    /// BungeeCord legacy `Handshake.server_address` (`\0ip\0uuid\0properties`).
    Legacy,
    /// BungeeGuard token inside `Handshake.server_address` properties.
    BungeeGuard,
    /// Velocity Modern Forwarding (`velocity:player_info` HMAC-SHA256).
    Modern,
}

/// Serializable `limbo.toml` configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LimboConfigFile {
    /// Configuration schema version (currently `1`).
    #[serde(default = "default_config_version")]
    pub config_version: u32,
    /// Address and port to listen on (e.g., `"127.0.0.1:25566"`).
    pub bind_addr: String,
    /// Optional IP address override (paired with `server_port` in `limbo.toml`).
    #[serde(default)]
    pub server_ip: Option<String>,
    /// Optional port override (paired with `server_ip` in `limbo.toml`).
    #[serde(default)]
    pub server_port: Option<u16>,
    /// Enable TCP Fast Open on Linux listeners.
    #[serde(default)]
    pub tcp_fast_open: bool,
    /// Expected proxy forwarding mode (`"modern"`, `"legacy"`, `"bungeeguard"`, or `"none"`).
    pub forwarding_mode: LimboForwardingMode,
    /// Shared secret for `modern` (Velocity) or `bungeeguard` forwarding.
    pub forwarding_secret: String,
    /// Server list MOTD (used when pinged directly).
    pub motd: String,
    /// Optional path to a 64x64 PNG server icon (`server-icon.png`).
    #[serde(default = "default_favicon_path")]
    pub favicon_path: String,
    /// Maximum players reported in Status / PlayLogin.
    pub max_players: i32,
    /// Client view distance in chunks.
    pub view_distance: i32,
    /// Game mode (`0`=Survival, `1`=Creative, `2`=Adventure, `3`=Spectator).
    pub game_mode: u8,
    /// Spawn X coordinate.
    pub spawn_x: f64,
    /// Spawn Y coordinate.
    pub spawn_y: f64,
    /// Spawn Z coordinate.
    pub spawn_z: f64,
    /// Brand string sent on `minecraft:brand` during Configuration.
    pub brand: String,
    /// Optional target server name for `/lobby` / `/hub` via `bungeecord:main` `Connect`.
    pub reconnect_server: Option<String>,
    /// KeepAlive interval in seconds.
    pub keep_alive_interval_secs: u64,
    /// Maximum allowed uncompressed packet size in bytes.
    pub max_packet_size: usize,
    /// Optional HTTP bind address for Prometheus `/metrics` (e.g., `"127.0.0.1:9101"`).
    #[serde(default)]
    pub metrics_bind_addr: Option<String>,
    /// Optional bearer token required as `Authorization: Bearer <token>`
    /// on the `/metrics` endpoint. When unset, `/metrics` is
    /// unauthenticated (only safe on loopback). Never auto-generated:
    /// the operator sets it explicitly.
    #[serde(default)]
    pub metrics_token: Option<String>,
    /// Optional title shown to waiting players.
    #[serde(default)]
    pub title: String,
    /// Optional subtitle shown to waiting players.
    #[serde(default)]
    pub subtitle: String,
    /// Optional actionbar message shown to waiting players.
    #[serde(default)]
    pub actionbar: String,
    /// Optional bossbar text shown to waiting players.
    #[serde(default)]
    pub bossbar_text: String,
    /// Bossbar color (`"yellow"`, `"green"`, `"blue"`, `"red"`, `"purple"`, `"white"`).
    #[serde(default = "default_bossbar_color")]
    pub bossbar_color: String,
    /// Bossbar style (`"progress"`, `"notched_6"`, `"notched_10"`, `"notched_12"`, `"notched_20"`).
    #[serde(default = "default_bossbar_style")]
    pub bossbar_style: String,
    /// Periodic chat messages sent to waiting players.
    #[serde(default)]
    pub chat_messages: Vec<String>,
    /// Interval in seconds between periodic `chat_messages`.
    #[serde(default = "default_chat_interval_secs")]
    pub chat_interval_secs: u64,
    /// Optional path to a static pre-baked schematic/chunk file (defaults to void spawn).
    #[serde(default)]
    pub schematic_path: String,
}

fn default_bossbar_color() -> String {
    "yellow".into()
}

fn default_bossbar_style() -> String {
    "progress".into()
}

const fn default_chat_interval_secs() -> u64 {
    15
}

fn default_config_version() -> u32 {
    LIMBO_CONFIG_VERSION
}

fn default_favicon_path() -> String {
    "server-icon.png".into()
}

impl Default for LimboConfigFile {
    fn default() -> Self {
        Self {
            config_version: LIMBO_CONFIG_VERSION,
            bind_addr: "127.0.0.1:25566".into(),
            server_ip: None,
            server_port: None,
            tcp_fast_open: false,
            forwarding_mode: LimboForwardingMode::None,
            forwarding_secret: "change-me-radbyte-secret".into(),
            motd: "RadLimbo".into(),
            favicon_path: default_favicon_path(),
            max_players: 1000,
            view_distance: 2,
            game_mode: 3,
            spawn_x: 0.5,
            spawn_y: 64.0,
            spawn_z: 0.5,
            brand: "RadLimbo".into(),
            reconnect_server: Some("lobby".into()),
            keep_alive_interval_secs: 15,
            max_packet_size: 2 * 1024 * 1024,
            metrics_bind_addr: None,
            metrics_token: None,
            title: String::new(),
            subtitle: String::new(),
            actionbar: String::new(),
            bossbar_text: String::new(),
            bossbar_color: default_bossbar_color(),
            bossbar_style: default_bossbar_style(),
            chat_messages: Vec::new(),
            chat_interval_secs: default_chat_interval_secs(),
            schematic_path: String::new(),
        }
    }
}

/// True when `addr` is loopback (incl. IPv4-mapped IPv6 loopback).
fn is_loopback_bind(addr: SocketAddr) -> bool {
    match addr.ip() {
        std::net::IpAddr::V4(ip) => ip.is_loopback(),
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Config keys that are still parsed for compatibility but never used at
/// runtime (`title`, `subtitle`, `actionbar`, `bossbar_text`,
/// `chat_messages`, `schematic_path`). Returns the names of those set to a
/// non-default/non-empty value in `file`.
fn limbo_dead_config_warnings(file: &LimboConfigFile) -> Vec<&'static str> {
    let mut warnings = Vec::new();
    if !file.title.is_empty() {
        warnings.push("title");
    }
    if !file.subtitle.is_empty() {
        warnings.push("subtitle");
    }
    if !file.actionbar.is_empty() {
        warnings.push("actionbar");
    }
    if !file.bossbar_text.is_empty() {
        warnings.push("bossbar_text");
    }
    if !file.chat_messages.is_empty() {
        warnings.push("chat_messages");
    }
    if !file.schematic_path.is_empty() {
        warnings.push("schematic_path");
    }
    warnings
}

/// True when direct logins are unverified (`forwarding_mode = none`) yet
/// reachable from non-local peers, so any username can be impersonated.
fn should_warn_direct_login(bind_addr: SocketAddr, mode: LimboForwardingMode) -> bool {
    mode == LimboForwardingMode::None && !is_loopback_bind(bind_addr)
}

/// Validated runtime configuration for `RadLimbo`.
#[derive(Debug, Clone)]
pub struct LimboConfig {
    /// Parsed socket address to bind.
    pub bind_addr: SocketAddr,
    /// Enable TCP Fast Open on Linux listeners.
    pub tcp_fast_open: bool,
    /// Expected forwarding mode.
    pub forwarding_mode: LimboForwardingMode,
    /// Shared secret bytes.
    pub forwarding_secret: Vec<u8>,
    /// Server list MOTD.
    pub motd: String,
    /// Pre-encoded `data:image/png;base64,...` favicon if present.
    pub favicon: Option<String>,
    /// Maximum players reported.
    pub max_players: i32,
    /// View distance in chunks.
    pub view_distance: i32,
    /// Player game mode (`0..=3`).
    pub game_mode: u8,
    /// Spawn X coordinate.
    pub spawn_x: f64,
    /// Spawn Y coordinate.
    pub spawn_y: f64,
    /// Spawn Z coordinate.
    pub spawn_z: f64,
    /// `minecraft:brand` string.
    pub brand: String,
    /// Optional `bungeecord:main` `Connect` target for `/lobby` / `/hub`.
    pub reconnect_server: Option<String>,
    /// KeepAlive interval.
    pub keep_alive_interval: Duration,
    /// Maximum uncompressed packet size.
    pub max_packet_size: usize,
    /// Optional HTTP bind address for Prometheus `/metrics`.
    pub metrics_bind_addr: Option<SocketAddr>,
    /// Optional bearer token required on `/metrics` (`Authorization: Bearer <token>`).
    pub metrics_token: Option<String>,
    /// Optional title shown to waiting players.
    #[allow(dead_code)]
    pub title: String,
    /// Optional subtitle shown to waiting players.
    #[allow(dead_code)]
    pub subtitle: String,
    /// Optional actionbar message shown to waiting players.
    #[allow(dead_code)]
    pub actionbar: String,
    /// Optional bossbar text shown to waiting players.
    #[allow(dead_code)]
    pub bossbar_text: String,
    /// Bossbar color.
    #[allow(dead_code)]
    pub bossbar_color: String,
    /// Bossbar style.
    #[allow(dead_code)]
    pub bossbar_style: String,
    /// Periodic chat messages sent to waiting players.
    #[allow(dead_code)]
    pub chat_messages: Vec<String>,
    /// Interval in seconds between periodic `chat_messages`.
    #[allow(dead_code)]
    pub chat_interval_secs: u64,
    /// Optional path to a static pre-baked schematic/chunk file.
    #[allow(dead_code)]
    pub schematic_path: String,
}

impl LimboConfig {
    /// Builds validated runtime config from a [`LimboConfigFile`].
    pub fn from_file_struct(file: LimboConfigFile) -> Result<Self, String> {
        if matches!(
            file.forwarding_mode,
            LimboForwardingMode::Modern | LimboForwardingMode::BungeeGuard
        ) && (file.forwarding_secret.is_empty()
            || file.forwarding_secret == "change-me-radbyte-secret"
            || file.forwarding_secret.len() < 16)
        {
            return Err(
                "forwarding secret must be set to a private value of at least 16 characters \
                 (the shipped placeholder is public and rejected)"
                    .to_owned(),
            );
        }
        if !file.spawn_x.is_finite() || !file.spawn_y.is_finite() || !file.spawn_z.is_finite() {
            return Err("spawn coordinates must be finite".to_owned());
        }
        let base_addr: SocketAddr = file
            .bind_addr
            .parse()
            .map_err(|e| format!("invalid bind_addr '{}': {e}", file.bind_addr))?;
        let ip = match file
            .server_ip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(ip_str) => ip_str
                .parse()
                .map_err(|e| format!("invalid server_ip '{ip_str}': {e}"))?,
            None => base_addr.ip(),
        };
        let port = file.server_port.unwrap_or_else(|| base_addr.port());
        let bind_addr = SocketAddr::new(ip, port);
        if should_warn_direct_login(bind_addr, file.forwarding_mode) {
            tracing::warn!(
                %bind_addr,
                "forwarding_mode=none on a non-loopback bind: anyone who can reach this port can log in directly with any username (the offline UUID is derived from the name), impersonating any player. Keep RadLimbo behind RadProxy/a private network or set a forwarding mode; backend ports must never be public."
            );
        }
        let dead_keys = limbo_dead_config_warnings(&file);
        if !dead_keys.is_empty() {
            tracing::warn!(
                "limbo config keys are parsed for compatibility but not used at runtime and will be ignored: {}",
                dead_keys.join(", ")
            );
        }
        let metrics_bind_addr = match file
            .metrics_bind_addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(
                raw.parse::<SocketAddr>()
                    .map_err(|e| format!("invalid metrics_bind_addr '{raw}': {e}"))?,
            ),
            None => None,
        };
        let metrics_token = file
            .metrics_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        if let Some(metrics_addr) = metrics_bind_addr
            && metrics_token.is_none()
            && !is_loopback_bind(metrics_addr)
        {
            tracing::warn!(
                addr = %metrics_addr,
                "metrics endpoint binds a non-loopback address without authentication (set metrics_token for Bearer auth)"
            );
        }
        Ok(Self {
            bind_addr,
            tcp_fast_open: file.tcp_fast_open,
            forwarding_mode: file.forwarding_mode,
            forwarding_secret: file.forwarding_secret.into_bytes(),
            motd: file.motd,
            favicon: rad_core::load_favicon_data_uri(&file.favicon_path),
            max_players: file.max_players.max(1),
            view_distance: file.view_distance.clamp(2, 32),
            game_mode: file.game_mode.min(3),
            spawn_x: file.spawn_x,
            spawn_y: file.spawn_y,
            spawn_z: file.spawn_z,
            brand: file.brand,
            reconnect_server: file.reconnect_server,
            keep_alive_interval: Duration::from_secs(file.keep_alive_interval_secs.max(1)),
            max_packet_size: file.max_packet_size.max(4096),
            metrics_bind_addr,
            metrics_token,
            title: file.title.clone(),
            subtitle: file.subtitle.clone(),
            actionbar: file.actionbar.clone(),
            bossbar_text: file.bossbar_text.clone(),
            bossbar_color: file.bossbar_color.clone(),
            bossbar_style: file.bossbar_style.clone(),
            chat_messages: file.chat_messages.clone(),
            chat_interval_secs: file.chat_interval_secs.max(1),
            schematic_path: file.schematic_path.clone(),
        })
    }

    /// Loads `limbo.toml` / `limbo.properties` from disk (migrating legacy formats if present) or writes defaults on first start.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        if path.extension().is_some_and(|ext| ext == "toml") {
            let parsed = if path.exists() {
                let raw = std::fs::read_to_string(path)
                    .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
                if raw
                    .trim_start_matches('\u{feff}')
                    .starts_with("# RadByte configuration")
                {
                    let migrated = read_limbo_properties(&raw)
                        .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
                    std::fs::write(path, write_limbo_toml(&migrated))
                        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
                    migrated
                } else {
                    parse_limbo_toml(&raw)
                        .map_err(|e| format!("failed to parse {}: {e}", path.display()))?
                }
            } else {
                let legacy = path.with_file_name("radlimbo.toml");
                let defaults = if legacy.exists() {
                    let raw = std::fs::read_to_string(&legacy)
                        .map_err(|e| format!("failed to read {}: {e}", legacy.display()))?;
                    parse_limbo_toml(&raw)
                        .map_err(|e| format!("failed to parse {}: {e}", legacy.display()))?
                } else {
                    LimboConfigFile::default()
                };
                std::fs::write(path, write_limbo_toml(&defaults))
                    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
                defaults
            };
            return Self::from_file_struct(parsed);
        }
        if !path.exists() {
            let legacy = path.with_file_name("radlimbo.toml");
            let defaults = if legacy.exists() {
                let raw = std::fs::read_to_string(&legacy)
                    .map_err(|e| format!("failed to read {}: {e}", legacy.display()))?;
                toml::from_str::<LimboConfigFile>(&raw)
                    .map_err(|e| format!("failed to parse {}: {e}", legacy.display()))?
            } else {
                LimboConfigFile::default()
            };
            let props_text = write_limbo_properties(&defaults)?;
            std::fs::write(path, props_text)
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            return Self::from_file_struct(defaults);
        }

        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let parsed = read_limbo_properties(&raw)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        Self::from_file_struct(parsed)
    }
}

fn parse_limbo_toml(raw: &str) -> Result<LimboConfigFile, String> {
    let mut table: toml::Table = toml::from_str(raw).map_err(|e| e.to_string())?;
    for section in [
        "network",
        "forwarding",
        "status",
        "waiting_room",
        "spawn",
        "timeouts",
        "limits",
    ] {
        if let Some(toml::Value::Table(sub)) = table.remove(section) {
            for (k, v) in sub {
                table.insert(k, v);
            }
        }
    }
    toml::Value::Table(table)
        .try_into::<LimboConfigFile>()
        .map_err(|e| e.to_string())
}

fn write_limbo_toml(file: &LimboConfigFile) -> String {
    let base_addr: SocketAddr = file
        .bind_addr
        .parse()
        .unwrap_or_else(|_| "127.0.0.1:25566".parse().unwrap());
    let server_ip = file
        .server_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| base_addr.ip().to_string());
    let server_port = file.server_port.unwrap_or_else(|| base_addr.port());
    let forwarding = match file.forwarding_mode {
        LimboForwardingMode::None => "none",
        LimboForwardingMode::Legacy => "legacy",
        LimboForwardingMode::BungeeGuard => "bungeeguard",
        LimboForwardingMode::Modern => "modern",
    };
    let mut out = format!(
        r#"# ==============================================================================
#  ____      _    ____  _     ___ __  __ ____   ___
# |  _ \    / \  |  _ \| |   |_ _|  \/  | __ ) / _ \
# | |_) |  / _ \ | | | | |    | || |\/| |  _ \| | | |
# |  _ <  / ___ \| |_| | |___ | || |  | | |_) | |_| |
# |_| \_\/_/   \_\____/|_____|___|_|  |_|____/ \___/
#
# limbo.toml — RadLimbo Configuration
# ==============================================================================

# Internal config schema version (do not edit manually).
config_version = {config_version}

[network]
# IP address to listen on ("0.0.0.0" = all interfaces, "127.0.0.1" = local only).
server_ip = {server_ip:?}
# Port the limbo server listens on.
server_port = {server_port}
# Enable TCP Fast Open on Linux listeners.
tcp_fast_open = {tcp_fast_open}

[forwarding]
# Forwarding expected from RadProxy / Velocity:
#   "none" | "legacy" (BungeeCord) | "bungeeguard" | "modern" (Velocity)
forwarding_mode = {forwarding:?}
# Shared secret for "modern" or "bungeeguard" forwarding (must match proxy.toml).
forwarding_secret = {forwarding_secret:?}

[status]
# Message of the Day shown if pinged directly.
motd = {motd:?}
# Optional path to a 64x64 PNG server icon (server-icon.png).
favicon_path = {favicon_path:?}
# Maximum players reported in Status / PlayLogin.
max_players = {max_players}

[waiting_room]
# Game mode: 0 = Survival, 1 = Creative, 2 = Adventure, 3 = Spectator.
game_mode = {game_mode}
# Client view distance in chunks.
view_distance = {view_distance}
# Server brand shown on the client F3 debug screen.
brand = {brand:?}

[spawn]
spawn_x = {spawn_x}
spawn_y = {spawn_y}
spawn_z = {spawn_z}

[timeouts]
keep_alive_interval_secs = {keep_alive}
max_packet_size = {max_packet_size}
"#,
        config_version = file.config_version,
        server_ip = server_ip,
        server_port = server_port,
        tcp_fast_open = file.tcp_fast_open,
        forwarding = forwarding,
        forwarding_secret = file.forwarding_secret,
        motd = file.motd,
        favicon_path = file.favicon_path,
        max_players = file.max_players,
        view_distance = file.view_distance,
        game_mode = file.game_mode,
        spawn_x = file.spawn_x,
        spawn_y = file.spawn_y,
        spawn_z = file.spawn_z,
        brand = file.brand,
        keep_alive = file.keep_alive_interval_secs,
        max_packet_size = file.max_packet_size,
    );
    if let Some(ref srv) = file.reconnect_server {
        out.push_str(&format!("reconnect_server = {srv:?}\n"));
    } else {
        out.push_str("# reconnect_server = \"lobby\"\n");
    }
    if let Some(ref metrics) = file.metrics_bind_addr {
        out.push_str(&format!("metrics_bind_addr = {metrics:?}\n"));
    } else {
        out.push_str("# metrics_bind_addr = \"127.0.0.1:9101\"\n");
    }
    if let Some(ref token) = file.metrics_token {
        out.push_str(&format!("metrics_token = {token:?}\n"));
    } else {
        out.push_str(
            "# metrics_token = \"...\"  # Optional Bearer token required on /metrics (Authorization: Bearer <token>)\n",
        );
    }
    out
}

fn write_limbo_properties(file: &LimboConfigFile) -> Result<String, String> {
    let addr: SocketAddr = file
        .bind_addr
        .parse()
        .map_err(|e| format!("invalid bind_addr '{}': {e}", file.bind_addr))?;
    let forwarding = match file.forwarding_mode {
        LimboForwardingMode::None => "none",
        LimboForwardingMode::Legacy => "legacy",
        LimboForwardingMode::BungeeGuard => "bungeeguard",
        LimboForwardingMode::Modern => "modern",
    };
    let gamemode = match file.game_mode {
        0 => "survival",
        1 => "creative",
        2 => "adventure",
        _ => "spectator",
    };
    let mut out = String::new();
    out.push_str("# RadLimbo Configuration (Minecraft 26.3 / protocol 777)\n");
    out.push_str(&format!("config-version={}\n\n", file.config_version));
    out.push_str("# Network and forwarding\n");
    out.push_str(&format!("server-ip={}\n", addr.ip()));
    out.push_str(&format!("server-port={}\n", addr.port()));
    out.push_str(&format!("forwarding-mode={forwarding}\n"));
    out.push_str(&format!("forwarding-secret={}\n\n", file.forwarding_secret));
    out.push_str("# Status and waiting room gameplay\n");
    out.push_str(&format!("motd={}\n", file.motd));
    out.push_str(&format!("max-players={}\n", file.max_players));
    out.push_str(&format!("view-distance={}\n", file.view_distance));
    out.push_str(&format!("gamemode={gamemode}\n\n"));
    out.push_str("# Spawn coordinates\n");
    out.push_str(&format!("spawn-x={}\n", file.spawn_x));
    out.push_str(&format!("spawn-y={}\n", file.spawn_y));
    out.push_str(&format!("spawn-z={}\n\n", file.spawn_z));
    out.push_str("# Messages and reconnect target\n");
    out.push_str(&format!("brand={}\n", file.brand));
    if let Some(ref reconnect) = file.reconnect_server {
        out.push_str(&format!("reconnect-server={reconnect}\n"));
    }
    out.push_str(&format!(
        "keep-alive-interval-secs={}\n",
        file.keep_alive_interval_secs
    ));
    out.push_str(&format!("max-packet-size={}\n", file.max_packet_size));
    if let Some(ref metrics) = file.metrics_bind_addr {
        out.push_str(&format!("metrics-bind-addr={metrics}\n"));
    } else {
        out.push_str("# metrics-bind-addr=127.0.0.1:9101\n");
    }
    if let Some(ref token) = file.metrics_token {
        out.push_str(&format!("metrics-token={token}\n"));
    } else {
        out.push_str(
            "# metrics-token=...  # Optional Bearer token required on /metrics (Authorization: Bearer <token>)\n",
        );
    }
    Ok(out)
}

fn read_limbo_properties(raw: &str) -> Result<LimboConfigFile, String> {
    let mut cfg = LimboConfigFile::default();
    let mut server_ip: Option<String> = None;
    let mut server_port: Option<u16> = None;
    let mut explicit_bind: Option<String> = None;

    for (idx, line) in raw.lines().enumerate() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let (key, val) = line
            .split_once('=')
            .ok_or_else(|| format!("line {}: expected key=value", idx + 1))?;
        let key = key.trim().replace('_', "-").to_ascii_lowercase();
        let val = val.trim().trim_matches('"');
        match key.as_str() {
            "config-version" => {
                cfg.config_version = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid config-version", idx + 1))?;
            }
            "bind-addr" | "bind-address" => {
                explicit_bind = Some(val.to_owned());
            }
            "server-ip" => {
                server_ip = Some(val.to_owned());
            }
            "server-port" => {
                server_port = Some(
                    val.parse()
                        .map_err(|_| format!("line {}: invalid server-port", idx + 1))?,
                );
            }
            "forwarding-mode" => {
                cfg.forwarding_mode = match val.to_ascii_lowercase().as_str() {
                    "none" => LimboForwardingMode::None,
                    "legacy" => LimboForwardingMode::Legacy,
                    "bungeeguard" => LimboForwardingMode::BungeeGuard,
                    "modern" => LimboForwardingMode::Modern,
                    _ => {
                        return Err(format!("line {}: invalid forwarding-mode '{val}'", idx + 1));
                    }
                };
            }
            "forwarding-secret" => cfg.forwarding_secret = val.to_owned(),
            "motd" => cfg.motd = val.to_owned(),
            "max-players" => {
                cfg.max_players = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid max-players", idx + 1))?;
            }
            "view-distance" => {
                cfg.view_distance = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid view-distance", idx + 1))?;
            }
            "gamemode" | "game-mode" => {
                cfg.game_mode = match val.to_ascii_lowercase().as_str() {
                    "survival" | "0" => 0,
                    "creative" | "1" => 1,
                    "adventure" | "2" => 2,
                    "spectator" | "3" => 3,
                    _ => return Err(format!("line {}: invalid gamemode '{val}'", idx + 1)),
                };
            }
            "spawn-x" => {
                cfg.spawn_x = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid spawn-x", idx + 1))?;
            }
            "spawn-y" => {
                cfg.spawn_y = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid spawn-y", idx + 1))?;
            }
            "spawn-z" => {
                cfg.spawn_z = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid spawn-z", idx + 1))?;
            }
            "brand" => cfg.brand = val.to_owned(),
            "welcome-message" | "welcome_message" => {}
            "reconnect-server" => {
                cfg.reconnect_server = if val.is_empty() {
                    None
                } else {
                    Some(val.to_owned())
                };
            }
            "keep-alive-interval-secs" => {
                cfg.keep_alive_interval_secs = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid keep-alive-interval-secs", idx + 1))?;
            }
            "max-packet-size" => {
                cfg.max_packet_size = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid max-packet-size", idx + 1))?;
            }
            "metrics-bind-addr" => {
                cfg.metrics_bind_addr = if val.is_empty() {
                    None
                } else {
                    Some(val.to_owned())
                };
            }
            "metrics-token" => {
                cfg.metrics_token = if val.is_empty() {
                    None
                } else {
                    Some(val.to_owned())
                };
            }
            k if k.starts_with("auto-update") || k.starts_with("auto_update") => {}
            other => {
                return Err(format!("line {}: unknown property '{other}'", idx + 1));
            }
        }
    }

    if let Some(bind) = explicit_bind {
        cfg.bind_addr = bind;
    } else if server_ip.is_some() || server_port.is_some() {
        let default_addr: SocketAddr = cfg
            .bind_addr
            .parse()
            .unwrap_or_else(|_| "127.0.0.1:25566".parse().unwrap());
        let ip = server_ip
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_addr.ip().to_string());
        let port = server_port.unwrap_or_else(|| default_addr.port());
        cfg.bind_addr = format!("{ip}:{port}");
    }

    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_finite_spawn_coordinates() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for axis in 0..3 {
                let mut file = LimboConfigFile::default();
                match axis {
                    0 => file.spawn_x = value,
                    1 => file.spawn_y = value,
                    _ => file.spawn_z = value,
                }
                assert!(LimboConfig::from_file_struct(file).is_err());
            }
        }
    }

    #[test]
    fn default_limbo_config_validates() {
        let cfg = LimboConfig::from_file_struct(LimboConfigFile::default()).unwrap();
        assert_eq!(cfg.bind_addr, "127.0.0.1:25566".parse().unwrap());
        assert_eq!(cfg.forwarding_mode, LimboForwardingMode::None);
        assert_eq!(cfg.game_mode, 3);
    }

    #[test]
    fn direct_login_warning_only_for_none_on_non_loopback_bind() {
        assert!(should_warn_direct_login(
            "0.0.0.0:25566".parse().unwrap(),
            LimboForwardingMode::None
        ));
        assert!(should_warn_direct_login(
            "192.168.1.10:25566".parse().unwrap(),
            LimboForwardingMode::None
        ));
        assert!(!should_warn_direct_login(
            "127.0.0.1:25566".parse().unwrap(),
            LimboForwardingMode::None
        ));
        assert!(!should_warn_direct_login(
            "[::1]:25566".parse().unwrap(),
            LimboForwardingMode::None
        ));
        assert!(!should_warn_direct_login(
            "0.0.0.0:25566".parse().unwrap(),
            LimboForwardingMode::Modern
        ));
    }

    #[test]
    fn dead_config_warnings_list_only_set_keys() {
        let mut file = LimboConfigFile::default();
        assert!(limbo_dead_config_warnings(&file).is_empty());

        file.title = "Hello".into();
        file.chat_messages = vec!["hi".into()];
        file.schematic_path = "x.schem".into();
        assert_eq!(
            limbo_dead_config_warnings(&file),
            vec!["title", "chat_messages", "schematic_path"]
        );

        // Parsing is kept for compatibility: setting dead keys only warns.
        assert!(LimboConfig::from_file_struct(file).is_ok());
    }

    #[test]
    fn properties_round_trip_validates() {
        let defaults = LimboConfigFile::default();
        let props = write_limbo_properties(&defaults).unwrap();
        let parsed = read_limbo_properties(&props).unwrap();
        let cfg = LimboConfig::from_file_struct(parsed).unwrap();
        assert_eq!(cfg.bind_addr, "127.0.0.1:25566".parse().unwrap());
        assert_eq!(cfg.game_mode, 3);
        assert_eq!(cfg.view_distance, 2);
    }

    #[test]
    fn metrics_token_roundtrips_toml_and_properties_and_empty_means_none() {
        let file = LimboConfigFile {
            metrics_bind_addr: Some("127.0.0.1:9101".into()),
            metrics_token: Some("s3cret".into()),
            ..Default::default()
        };

        let toml_text = write_limbo_toml(&file);
        assert!(
            toml_text.contains("metrics_token = \"s3cret\""),
            "{toml_text}"
        );
        assert_eq!(
            parse_limbo_toml(&toml_text)
                .unwrap()
                .metrics_token
                .as_deref(),
            Some("s3cret")
        );
        assert!(
            write_limbo_toml(&LimboConfigFile::default()).contains("# metrics_token = \"...\"")
        );

        let props = write_limbo_properties(&file).unwrap();
        assert!(props.contains("metrics-token=s3cret"), "{props}");
        assert!(
            props.contains("metrics-bind-addr=127.0.0.1:9101"),
            "{props}"
        );
        let parsed = read_limbo_properties(&props).unwrap();
        assert_eq!(parsed.metrics_token.as_deref(), Some("s3cret"));
        assert_eq!(parsed.metrics_bind_addr.as_deref(), Some("127.0.0.1:9101"));
        let cfg = LimboConfig::from_file_struct(parsed).unwrap();
        assert_eq!(cfg.metrics_token.as_deref(), Some("s3cret"));

        let empty = read_limbo_properties("metrics-token=\n").unwrap();
        assert_eq!(
            LimboConfig::from_file_struct(empty).unwrap().metrics_token,
            None
        );
    }
}
