//! Configuration (`rad.properties` with legacy `radproxy.toml` compatibility) for `RadProxy`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rad_core::prelude::*;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

/// Player identity forwarding mode to backend servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ForwardingMode {
    /// Direct pass-through without forwarding real player IP/UUID.
    #[default]
    None,
    /// BungeeCord legacy IP/UUID forwarding via `Handshake.server_address`.
    Legacy,
    /// BungeeGuard token forwarding via `Handshake.server_address` properties.
    BungeeGuard,
    /// Velocity Modern Forwarding (`HMAC-SHA256` signed `velocity:player_info`).
    Modern,
}

/// Server List Ping passthrough mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PingPassthroughMode {
    /// Serve the proxy's own MOTD, favicon, and online player count.
    #[default]
    None,
    /// Pass through player counts/sample from the default backend.
    Players,
    /// Pass through MOTD description from the default backend.
    Description,
    /// Pass through description, players, and favicon from the default backend.
    All,
}

/// Load-balancing strategy for `[server_groups]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LoadBalanceStrategy {
    /// Route to the backend in the group with the fewest active players.
    #[default]
    LeastPlayers,
    /// Rotate sequentially across backends in the group.
    RoundRobin,
}

/// Backend reconnect strategy used when a held session rejoins a restarted backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconnectMode {
    /// Silent reconnect without replaying `StartConfiguration` when the
    /// recorded deterministic configuration transcript still matches.
    #[default]
    Seamless,
    /// Accelerated reconnect through a fresh `StartConfiguration` exchange.
    FastReconfigure,
}

/// Current `rad.toml` schema version.
pub const CONFIG_VERSION: u32 = 2;

/// Serializable `rad.toml` configuration.
/// `[hold]` configuration section for up to 10-minute session holding.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct HoldConfig {
    pub enabled: bool,
    pub hold_on_join: bool,
    pub max_hold_seconds: u64,
    pub poll_interval_ms: u64,
    pub keepalive_interval_seconds: u64,
    pub freeze_in_place: bool,
    pub status_actionbar: String,
}

impl Default for HoldConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hold_on_join: true,
            max_hold_seconds: 60,
            poll_interval_ms: 100,
            keepalive_interval_seconds: 5,
            freeze_in_place: true,
            status_actionbar: "Server is restarting, holding your session...".into(),
        }
    }
}

/// `[ping]` configuration section for customizable Server List Ping (SLP).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct PingConfig {
    pub mode: String,
    pub motd_line1: String,
    pub motd_line2: String,
    pub reloading_motd_line1: String,
    pub reloading_motd_line2: String,
    pub max_players: i32,
    pub online_players_mode: String,
    pub fixed_online_players: i32,
    pub hover_sample: Vec<String>,
    pub version_name: String,
    pub override_version_display: bool,
    pub favicon_path: String,
    pub cache_seconds: u64,
}

impl Default for PingConfig {
    fn default() -> Self {
        Self {
            mode: "proxy".into(),
            motd_line1: "§b§lRadByte Network §7| §f1.7.2 – 1.21.x".into(),
            motd_line2: "§7Zero-disconnect proxy powered by Rust".into(),
            reloading_motd_line1: "§e§lRadByte Network §7| §6Reloading...".into(),
            reloading_motd_line2: "§7Active players are held safely — join back in a moment!"
                .into(),
            max_players: 100,
            online_players_mode: "actual".into(),
            fixed_online_players: 0,
            hover_sample: vec![
                "§bWelcome to RadByte!".into(),
                "§7Powered by RadProxy".into(),
            ],
            version_name: String::new(),
            override_version_display: false,
            favicon_path: "server-icon.png".into(),
            cache_seconds: 3,
        }
    }
}

/// Translates `&` color codes and `&#RRGGBB` hex codes into Minecraft `§` formatting.
#[must_use]
#[allow(dead_code)]
pub fn translate_motd_colors(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '&' && i + 7 < chars.len() && chars[i + 1] == '#' {
            let hex = &chars[i + 2..i + 8];
            if hex.iter().all(|c| c.is_ascii_hexdigit()) {
                out.push('§');
                out.push('x');
                for c in hex {
                    out.push('§');
                    out.push(c.to_ascii_lowercase());
                }
                i += 8;
                continue;
            }
        }
        if chars[i] == '&' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if "0123456789abcdefklmnorABCDEFKLMNOR".contains(next) {
                out.push('§');
                out.push(next.to_ascii_lowercase());
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct ProxyConfigFile {
    /// Configuration schema version (currently `1`).
    #[serde(default = "default_config_version")]
    pub config_version: u32,
    /// Address and port to listen on (e.g., `"0.0.0.0:25565"`).
    pub bind_addr: String,
    /// Optional IP address override (paired with `server_port` in `proxy.toml`).
    #[serde(default)]
    pub server_ip: Option<String>,
    /// Optional port override (paired with `server_ip` in `proxy.toml`).
    #[serde(default)]
    pub server_port: Option<u16>,
    /// Optional default backend server address (e.g., `"127.0.0.1:25566"`).
    pub backend_addr: Option<String>,
    /// Optional default server name from `[servers]` (used when `backend_addr` is unset).
    pub default_server: Option<String>,
    /// Named backend servers for routing and `/server <name>` switching.
    #[serde(default)]
    pub servers: HashMap<String, String>,
    /// Ordered list of server names from `[servers]` to try on connect or fallback.
    #[serde(default)]
    pub try_servers: Vec<String>,
    /// Hostname-to-server routing (`"play.example.com" = "lobby"`).
    #[serde(default)]
    pub forced_hosts: HashMap<String, String>,
    /// Whether to parse incoming HAProxy `PROXY` protocol (v1/v2) headers for real client IP.
    #[serde(default)]
    pub haproxy_protocol: bool,
    /// List of trusted reverse-proxy IPs allowed to send HAProxy `PROXY` headers.
    #[serde(default)]
    pub haproxy_trusted_proxies: Vec<IpAddr>,
    /// Explicit opt-in to accept HAProxy `PROXY` headers from any peer when `haproxy_trusted_proxies` is empty.
    #[serde(default)]
    pub haproxy_allow_untrusted: bool,
    /// Forwarding mode (`"none"`, `"legacy"`, `"bungeeguard"`, or `"modern"`).
    pub forwarding_mode: ForwardingMode,
    /// Shared secret used for Velocity Modern Forwarding or BungeeGuard token.
    pub forwarding_secret: String,
    /// Whether to authenticate players against Mojang's session servers (`AES-128-CFB8` + RSA).
    pub online_mode: bool,
    /// Explicit acknowledgement of the offline-mode admin-takeover risk:
    /// with `online_mode = false`, identity (and therefore `admins` rights)
    /// is derived from the freely chosen username, so anyone who knows an
    /// admin's name can claim it. Startup/reload fails closed when admins
    /// are configured on a non-loopback bind unless this is `true`.
    #[serde(default)]
    pub allow_offline_admin_risk: bool,
    /// Server list MOTD text.
    pub motd: String,
    /// Optional list of rotating/random MOTDs (overrides `motd` when non-empty).
    #[serde(default)]
    pub motds: Vec<String>,
    /// Optional path to a 64x64 PNG server icon (`server-icon.png`).
    pub favicon_path: String,
    /// Maximum player count advertised in `StatusResponse`.
    pub max_players: i32,
    /// Reject new logins once `online_players >= max_players` (admins bypass).
    #[serde(default)]
    pub enforce_max_players: bool,
    /// Status ping passthrough mode (`"none"`, `"players"`, `"description"`, `"all"`).
    #[serde(default)]
    pub ping_passthrough: PingPassthroughMode,
    /// Include online player names in the Status hover sample list.
    #[serde(default)]
    pub sample_players_in_ping: bool,
    /// Timeout in milliseconds for receiving the initial `Handshake` packet.
    pub handshake_timeout_ms: u64,
    /// Timeout in milliseconds for connecting to a backend server.
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    /// Maximum allowed uncompressed packet size in bytes.
    pub max_packet_size: usize,
    /// Maximum concurrent connections allowed from a single IP address (`0` = unlimited).
    pub max_connections_per_ip: usize,
    /// Maximum new connections per second allowed from a single IP address (`0` = unlimited).
    pub rate_limit_per_sec: u32,
    /// If `true`, kick the existing session when the same player joins again.
    #[serde(default = "default_true")]
    pub kick_existing_players: bool,
    /// Enable player whitelist (`whitelist` + `admins` are allowed).
    #[serde(default)]
    pub whitelist_enabled: bool,
    /// Enable maintenance mode (blocks non-admin logins and overrides status MOTD).
    #[serde(default)]
    pub maintenance_mode: bool,
    /// Status MOTD shown when `maintenance_mode` is enabled.
    #[serde(default = "default_maintenance_motd")]
    pub maintenance_motd: String,
    /// Disconnect message shown to non-admin players when `maintenance_mode` is enabled.
    #[serde(default = "default_maintenance_kick_message")]
    pub maintenance_kick_message: String,
    /// Optional Discord webhook URL for proxy alerts.
    #[serde(default)]
    pub discord_webhook_url: String,
    /// Send Discord alert when a backend goes down or recovers.
    #[serde(default = "default_true")]
    pub notify_backend_down: bool,
    /// Send Discord alert on auto-update / hot-upgrade events.
    #[serde(default = "default_true")]
    pub notify_updates: bool,
    /// Send Discord alert when rate limiting triggers repeatedly.
    #[serde(default = "default_true")]
    pub notify_rate_limit: bool,
    /// Status MOTD shown while the default backend is in a restart/hold cycle.
    #[serde(default = "default_restart_motd")]
    pub restart_motd: String,
    /// Optional fallback limbo server name for long backend restarts.
    #[serde(default)]
    pub limbo_server: String,
    /// Seconds to hold players before escalating to `limbo_server`.
    #[serde(default = "default_limbo_after_secs")]
    pub limbo_after_secs: u64,
    /// Whitelisted player usernames (case-insensitive).
    #[serde(default)]
    pub whitelist: Vec<String>,
    /// Banned player usernames (case-insensitive).
    #[serde(default)]
    pub banned_players: Vec<String>,
    /// Banned IP addresses.
    #[serde(default)]
    pub banned_ips: Vec<String>,
    /// Admin usernames allowed to run `/send`, `/alert`, `/find`, `/kick`, `/radproxy`.
    #[serde(default)]
    pub admins: Vec<String>,
    /// Per-server player allowlists (`server_name = ["Player1", ...]`).
    #[serde(default)]
    pub restricted_servers: HashMap<String, Vec<String>>,
    /// Optional HTTP bind address for Prometheus `/metrics` (e.g., `"127.0.0.1:9100"`).
    #[serde(default)]
    pub metrics_bind_addr: Option<String>,
    /// Optional bearer token required as `Authorization: Bearer <token>`
    /// on the `/metrics` endpoint (plan 2.11-metrics-proxy). When unset,
    /// `/metrics` is unauthenticated (only safe on loopback). Never
    /// auto-generated: the operator sets it explicitly.
    #[serde(default)]
    pub metrics_token: Option<String>,
    /// Optional override for the number of `rad-worker` threads on Unix
    /// (thread-per-core mode). When unset, workers are capped to the
    /// container's cgroup CPU quota (minimum 2, fallback: detected
    /// parallelism). Keeps memory proportional to the CPU a container may
    /// actually use. Valid range `1..=1024`.
    #[serde(default)]
    pub worker_threads: Option<usize>,
    /// Log player join/leave events.
    #[serde(default = "default_true")]
    pub log_player_connections: bool,
    /// Log proxy command executions.
    #[serde(default = "default_true")]
    pub log_command_executions: bool,
    /// Directory scanned for RadByte radons (`radons/`).
    pub radons_dir: String,
    /// Directory storing per-radon configuration files (`radonfigs/`).
    #[serde(default = "default_radonfigs_dir")]
    pub radonfigs_dir: String,
    /// Load-balancing strategy for `[server_groups]` (`"least_players"` or `"round_robin"`).
    #[serde(default)]
    pub load_balance_strategy: LoadBalanceStrategy,
    /// Named server groups for load balancing (`lobby = ["lobby-1", "lobby-2"]`).
    #[serde(default)]
    pub server_groups: HashMap<String, Vec<String>>,
    /// Handle BungeeCord plugin messaging (`bungeecord:main` / `BungeeCord`).
    #[serde(default = "default_true")]
    pub bungeecord_messaging: bool,
    /// Allow backend-initiated privileged BungeeCord actions affecting
    /// other players or all servers (`KickPlayer`, broadcast `Message`,
    /// `ConnectOther`, `Forward`/`ForwardToPlayer`, `ServerIp`,
    /// `PlayerList` with `ALL`). Defaults to `false`: unprivileged
    /// backends may still message/identify only their own session player.
    /// Set `true` only for fully trusted backends.
    #[serde(default)]
    pub backend_privileged_actions: bool,
    /// Optional `minecraft:brand` override shown in F3 (e.g., `"RadProxy"`).
    #[serde(default)]
    pub proxy_brand: Option<String>,
    /// `[hold]` session holding configuration.
    #[serde(default)]
    pub hold: HoldConfig,
    /// `[ping]` server list ping configuration.
    #[serde(default)]
    pub ping: PingConfig,
    /// Disconnect reasons that trigger seamless restart holding even without `RadBridge`.
    #[serde(default = "default_restart_disconnect_reasons")]
    pub restart_disconnect_reasons: Vec<String>,
    /// Hold players on unexpected backend TCP EOF / reset when `seamless_restart = true`.
    #[serde(default = "default_true")]
    pub hold_on_unexpected_eof: bool,
    /// Hold players in-world and reconnect automatically when the backend restarts.
    #[serde(default = "default_true", alias = "enabled")]
    pub seamless_restart: bool,
    /// Hold newly joining players if the target backend is offline/restarting.
    #[serde(default = "default_true")]
    pub hold_on_join: bool,
    /// Maximum seconds to hold a player waiting for a restarting backend.
    #[serde(
        default = "default_seamless_restart_timeout_secs",
        alias = "timeout_secs"
    )]
    pub seamless_restart_timeout_secs: u64,
    /// Polling interval in milliseconds when checking if a restarting backend is back online.
    #[serde(
        default = "default_seamless_restart_poll_ms",
        alias = "poll_interval_ms"
    )]
    pub seamless_restart_poll_ms: u64,
    /// Freeze player movement in place while holding during a backend restart.
    #[serde(default = "default_true", alias = "freeze_player")]
    pub seamless_restart_freeze: bool,
    /// Show a BossBar progress indicator while holding during a backend restart.
    #[serde(default = "default_true", alias = "show_bossbar")]
    pub seamless_restart_bossbar: bool,
    /// Chat/BossBar message shown to players while waiting for a restarting backend.
    #[serde(default = "default_seamless_restart_message", alias = "message")]
    pub seamless_restart_message: String,
    /// Backend reconnect strategy on restart (`"seamless"` or `"fast_reconfigure"`).
    #[serde(default)]
    pub reconnect_mode: ReconnectMode,
    /// Maximum bytes of stored serverbound configuration replies replayed
    /// during a silent reconnect (clamped to `4096..=262144` at load).
    #[serde(default = "default_reconnect_transcript_max_bytes")]
    pub reconnect_transcript_max_bytes: usize,
    /// ActionBar message shown to players while holding during a backend restart.
    #[serde(default = "default_restart_actionbar")]
    pub actionbar: String,
    /// Send native `Transfer` packet to `1.20.5+` clients on proxy `update` restart instead of kicking.
    #[serde(default = "default_true")]
    pub transfer_on_restart: bool,
    /// Optional public host override for `Transfer` on proxy restart (`None` = use client handshake host).
    #[serde(default)]
    pub transfer_host: Option<String>,
    /// Optional public port override for `Transfer` on proxy restart (`None` = use client handshake port).
    #[serde(default)]
    pub transfer_port: Option<u16>,
    /// Automatically return players from fallback/Limbo when their previous server recovers.
    #[serde(default = "default_true")]
    pub auto_return_from_fallback: bool,
    /// Optional path to a file containing the forwarding secret (`forwarding.secret`).
    #[serde(default)]
    pub forwarding_secret_file: Option<String>,
    /// Idle read timeout in milliseconds during active Play/Configuration (`0` = disabled).
    #[serde(default = "default_read_timeout_ms")]
    pub read_timeout_ms: u64,
    /// Pass client IP to Mojang `hasJoined` to block VPN/proxy connections (`online-mode`).
    #[serde(default)]
    pub prevent_client_proxy_connections: bool,
    /// Advertise Forge `FML` modinfo in Status Ping responses.
    #[serde(default)]
    pub announce_forge: bool,
    /// Packet compression threshold in bytes (`256` default, `-1` = disabled).
    #[serde(default = "default_compression_threshold")]
    pub compression_threshold: i32,
    /// Zlib compression level (`-1` = default, `0..=9`).
    #[serde(default = "default_compression_level")]
    pub compression_level: i32,
    /// Enable `TCP_FASTOPEN` on Linux listeners.
    #[serde(default)]
    pub tcp_fast_open: bool,
    /// Enable GameSpy4 UDP Query listener.
    #[serde(default)]
    pub query_enabled: bool,
    /// UDP port for GameSpy4 Query.
    #[serde(default = "default_query_port")]
    pub query_port: u16,
    /// Map name reported in GameSpy4 Query.
    #[serde(default = "default_query_map")]
    pub query_map: String,
    /// Whether to include loaded radons in GameSpy4 Query plugins list.
    #[serde(default)]
    pub query_show_plugins: bool,
}

fn default_read_timeout_ms() -> u64 {
    30_000
}

fn default_compression_threshold() -> i32 {
    256
}

fn default_compression_level() -> i32 {
    -1
}

fn default_restart_disconnect_reasons() -> Vec<String> {
    vec![
        "server closed".into(),
        "server restarting".into(),
        "server is restarting".into(),
        "restarting".into(),
        "shutting down".into(),
        "server stopping".into(),
        "stopping the server".into(),
        "proxy restarting".into(),
        "сервер рестартится".into(),
        "технічний рестарт".into(),
        "рестарт сервера".into(),
        "перезавантаження сервера".into(),
        "сервер перезавантажується".into(),
        "сервер выключается".into(),
        "перезагрузка сервера".into(),
        "техработы".into(),
    ]
}

fn default_query_port() -> u16 {
    25577
}

fn default_restart_actionbar() -> String {
    "Server is restarting, holding your session...".into()
}

fn default_query_map() -> String {
    "RadProxy".into()
}

fn default_connect_timeout_ms() -> u64 {
    1500
}

fn default_seamless_restart_timeout_secs() -> u64 {
    30
}

fn default_seamless_restart_poll_ms() -> u64 {
    200
}

fn default_reconnect_transcript_max_bytes() -> usize {
    65_536
}

fn default_seamless_restart_message() -> String {
    "Server is restarting, please wait...".into()
}

fn default_true() -> bool {
    true
}

fn default_radonfigs_dir() -> String {
    "radonfigs".into()
}

fn default_config_version() -> u32 {
    CONFIG_VERSION
}

impl Default for ProxyConfigFile {
    fn default() -> Self {
        let mut servers = HashMap::new();
        servers.insert("server".into(), "127.0.0.1:25566".into());

        Self {
            config_version: CONFIG_VERSION,
            bind_addr: "0.0.0.0:25565".into(),
            server_ip: None,
            server_port: None,
            backend_addr: None,
            default_server: Some("server".into()),
            servers,
            try_servers: vec!["server".into()],
            forced_hosts: HashMap::new(),
            haproxy_protocol: false,
            haproxy_trusted_proxies: Vec::new(),
            haproxy_allow_untrusted: false,
            // Secure generated default: no identity forwarding until the
            // operator opts in with a real secret (placeholder rejected).
            forwarding_mode: ForwardingMode::None,
            forwarding_secret: "change-me-radbyte-secret".into(),
            online_mode: true,
            allow_offline_admin_risk: false,
            motd: "RadProxy".into(),
            motds: Vec::new(),
            favicon_path: "server-icon.png".into(),
            max_players: 100,
            enforce_max_players: false,
            ping_passthrough: PingPassthroughMode::None,
            sample_players_in_ping: false,
            handshake_timeout_ms: 1500,
            connect_timeout_ms: default_connect_timeout_ms(),
            max_packet_size: 2 * 1024 * 1024,
            max_connections_per_ip: 16,
            rate_limit_per_sec: 25,
            kick_existing_players: true,
            whitelist_enabled: false,
            maintenance_mode: false,
            maintenance_motd: default_maintenance_motd(),
            maintenance_kick_message: default_maintenance_kick_message(),
            discord_webhook_url: String::new(),
            notify_backend_down: true,
            notify_updates: true,
            notify_rate_limit: true,
            restart_motd: default_restart_motd(),
            limbo_server: String::new(),
            limbo_after_secs: default_limbo_after_secs(),
            whitelist: Vec::new(),
            banned_players: Vec::new(),
            banned_ips: Vec::new(),
            admins: Vec::new(),
            restricted_servers: HashMap::new(),
            metrics_bind_addr: None,
            metrics_token: None,
            worker_threads: None,
            log_player_connections: true,
            log_command_executions: true,
            radons_dir: "radons".into(),
            radonfigs_dir: default_radonfigs_dir(),
            load_balance_strategy: LoadBalanceStrategy::LeastPlayers,
            server_groups: HashMap::new(),
            bungeecord_messaging: true,
            backend_privileged_actions: false,
            proxy_brand: Some("RadProxy".into()),
            seamless_restart: true,
            seamless_restart_timeout_secs: default_seamless_restart_timeout_secs(),
            seamless_restart_poll_ms: default_seamless_restart_poll_ms(),
            seamless_restart_freeze: true,
            seamless_restart_bossbar: true,
            seamless_restart_message: default_seamless_restart_message(),
            reconnect_mode: ReconnectMode::Seamless,
            reconnect_transcript_max_bytes: default_reconnect_transcript_max_bytes(),
            transfer_on_restart: true,
            transfer_host: None,
            transfer_port: None,
            auto_return_from_fallback: true,
            forwarding_secret_file: None,
            read_timeout_ms: default_read_timeout_ms(),
            prevent_client_proxy_connections: false,
            announce_forge: false,
            compression_threshold: default_compression_threshold(),
            compression_level: default_compression_level(),
            tcp_fast_open: false,
            query_enabled: false,
            query_port: default_query_port(),
            query_map: default_query_map(),
            query_show_plugins: false,
            hold: HoldConfig::default(),
            ping: PingConfig::default(),
            restart_disconnect_reasons: default_restart_disconnect_reasons(),
            hold_on_unexpected_eof: true,
            hold_on_join: true,
            actionbar: default_restart_actionbar(),
        }
    }
}

/// Validated runtime configuration for `RadProxy`.
#[derive(Debug, Clone)]
pub struct ProxyConfig {
    /// Configuration schema version.
    pub config_version: u32,
    /// Parsed listen address.
    pub bind_addr: SocketAddr,
    /// Optional parsed default backend address.
    pub backend_addr: Option<SocketAddr>,
    /// Named backend servers (`name -> SocketAddr`).
    pub servers: HashMap<String, SocketAddr>,
    /// Ordered fallback server names (`[servers]` keys) tried on connect/disconnect.
    pub try_servers: Vec<String>,
    /// Lowercased forced-host mapping (`host -> server_name`).
    pub forced_hosts: HashMap<String, String>,
    /// Whether HAProxy `PROXY` protocol v1/v2 headers are expected on incoming TCP streams.
    pub haproxy_protocol: bool,
    /// Trusted proxy IPs allowed to send HAProxy headers.
    pub haproxy_trusted_proxies: HashSet<IpAddr>,
    /// Explicit opt-in to accept HAProxy headers from any peer (not recommended for public binds).
    pub haproxy_allow_untrusted: bool,
    /// Player forwarding mode.
    pub forwarding_mode: ForwardingMode,
    /// Shared secret bytes for Velocity Modern Forwarding or BungeeGuard token.
    pub forwarding_secret: Vec<u8>,
    /// Whether online-mode Mojang authentication + encryption is enabled.
    pub online_mode: bool,
    /// Displayed server MOTD component.
    pub motd: TextComponent,
    /// Optional rotating MOTD components.
    pub motds: Vec<TextComponent>,
    /// Pre-encoded `data:image/png;base64,...` favicon if `server-icon.png` exists.
    /// `Arc<str>` so config clones/reloads and per-status-ping reads share
    /// the one allocation made at load time instead of copying the string.
    pub favicon: Option<Arc<str>>,
    /// Maximum player count advertised in `StatusResponse`.
    pub max_players: i32,
    /// Reject new logins once `online_players >= max_players` (admins bypass).
    pub enforce_max_players: bool,
    /// Status ping passthrough mode.
    pub ping_passthrough: PingPassthroughMode,
    /// Include online player names in Status hover sample.
    pub sample_players_in_ping: bool,
    /// Timeout for receiving the initial `Handshake` packet.
    pub handshake_timeout: Duration,
    /// Timeout for connecting to a backend server.
    pub connect_timeout: Duration,
    /// Maximum allowed packet size in bytes.
    pub max_packet_size: usize,
    /// Maximum concurrent connections per IP.
    pub max_connections_per_ip: usize,
    /// Maximum new connections per second per IP.
    pub rate_limit_per_sec: u32,
    /// Kick existing session when the same player joins again.
    pub kick_existing_players: bool,
    /// Enable player whitelist.
    pub whitelist_enabled: bool,
    /// Enable maintenance mode.
    pub maintenance_mode: bool,
    /// Status MOTD shown when maintenance mode is enabled.
    pub maintenance_motd: String,
    /// Disconnect message shown to non-admins when maintenance mode is enabled.
    pub maintenance_kick_message: String,
    /// Optional Discord webhook URL for proxy alerts.
    #[allow(dead_code)]
    pub discord_webhook_url: String,
    /// Send Discord alert when a backend goes down or recovers.
    #[allow(dead_code)]
    pub notify_backend_down: bool,
    /// Send Discord alert on auto-update / hot-upgrade events.
    #[allow(dead_code)]
    pub notify_updates: bool,
    /// Send Discord alert when rate limiting triggers repeatedly.
    #[allow(dead_code)]
    pub notify_rate_limit: bool,
    /// Status MOTD shown while the default backend is in a restart/hold cycle.
    pub restart_motd: String,
    /// Optional fallback limbo server name for long backend restarts.
    pub limbo_server: String,
    /// Seconds to hold players before escalating to `limbo_server`.
    pub limbo_after_secs: u64,
    /// Lowercased whitelisted usernames.
    pub whitelist: HashSet<String>,
    /// Lowercased banned usernames.
    pub banned_players: HashSet<String>,
    /// Banned client IP addresses.
    pub banned_ips: HashSet<IpAddr>,
    /// Lowercased admin usernames.
    pub admins: HashSet<String>,
    /// Per-server allowed usernames (`server_name -> lowercased usernames`).
    pub restricted_servers: HashMap<String, HashSet<String>>,
    /// Optional HTTP `/metrics` listen address.
    pub metrics_bind_addr: Option<SocketAddr>,
    /// Optional bearer token required on `/metrics`
    /// (`Authorization: Bearer <token>`); `None` = unauthenticated.
    pub metrics_token: Option<String>,
    /// Optional override for the number of Unix `rad-worker` threads;
    /// `None` = derive from the cgroup CPU quota (see `main.rs`).
    #[cfg_attr(not(unix), allow(dead_code))] // read only by the unix thread-per-core path
    pub worker_threads: Option<usize>,
    /// Log player join/leave events.
    pub log_player_connections: bool,
    /// Log proxy command executions.
    pub log_command_executions: bool,
    /// Path to the unified `radons/` directory.
    pub radons_dir: String,
    /// Path to the `radonfigs/` directory for radon configurations.
    pub radonfigs_dir: String,
    /// Load-balancing strategy for `[server_groups]`.
    pub load_balance_strategy: LoadBalanceStrategy,
    /// Named server groups for load balancing.
    pub server_groups: HashMap<String, Vec<String>>,
    /// Handle BungeeCord plugin messaging (`bungeecord:main`).
    pub bungeecord_messaging: bool,
    /// Allow backend-initiated privileged BungeeCord actions affecting
    /// other players or all servers.
    pub backend_privileged_actions: bool,
    /// Optional `minecraft:brand` override shown in F3.
    pub proxy_brand: Option<String>,
    /// Hold players in-world and reconnect automatically when the backend restarts.
    pub seamless_restart: bool,
    /// Maximum seconds to hold a player waiting for a restarting backend.
    pub seamless_restart_timeout_secs: u64,
    /// Polling interval in milliseconds when checking if a restarting backend is back online.
    pub seamless_restart_poll_ms: u64,
    /// Freeze player movement in place while holding during a backend restart.
    pub seamless_restart_freeze: bool,
    /// Show a BossBar progress indicator while holding during a backend restart.
    pub seamless_restart_bossbar: bool,
    /// ActionBar/chat message shown to players while waiting for a restarting backend.
    pub seamless_restart_message: String,
    /// Backend reconnect strategy on restart.
    #[allow(dead_code)] // read by the reconnect engine integration
    pub reconnect_mode: ReconnectMode,
    /// Maximum stored serverbound configuration reply bytes for silent reconnect replay.
    #[allow(dead_code)] // read by the reconnect engine integration
    pub reconnect_transcript_max_bytes: usize,
    /// Send native `Transfer` packet to `1.20.5+` clients on proxy `update` restart instead of kicking.
    pub transfer_on_restart: bool,
    /// Optional public host override for `Transfer` on proxy restart.
    pub transfer_host: Option<String>,
    /// Optional public port override for `Transfer` on proxy restart.
    pub transfer_port: Option<u16>,
    /// Automatically return players from fallback/Limbo when their previous server recovers.
    pub auto_return_from_fallback: bool,
    /// Idle read timeout during active Play/Configuration (`None` = disabled).
    pub read_timeout: Option<Duration>,
    /// Pass client IP to Mojang `hasJoined` to block VPN/proxy connections.
    pub prevent_client_proxy_connections: bool,
    /// Advertise Forge `FML` modinfo in Status Ping responses.
    pub announce_forge: bool,
    /// Packet compression threshold in bytes (`256` default, `-1` = disabled).
    pub compression_threshold: i32,
    /// Zlib compression level (`-1` = default, `0..=9`).
    pub compression_level: i32,
    /// Enable `TCP_FASTOPEN` on Linux listeners.
    pub tcp_fast_open: bool,
    /// Enable GameSpy4 UDP Query listener.
    pub query_enabled: bool,
    /// UDP port for GameSpy4 Query.
    pub query_port: u16,
    /// Map name reported in GameSpy4 Query.
    pub query_map: String,
    /// Whether to include loaded radons in GameSpy4 Query plugins list.
    pub query_show_plugins: bool,
    /// `[hold]` session holding configuration.
    pub hold: HoldConfig,
    /// `[ping]` server list ping configuration.
    #[allow(dead_code)]
    pub ping: PingConfig,
    /// Disconnect reasons that trigger seamless restart holding.
    pub restart_disconnect_reasons: Vec<String>,
    /// Hold players on unexpected backend TCP EOF / reset.
    pub hold_on_unexpected_eof: bool,
}

impl ProxyConfig {
    /// Loads configuration from `path`, creating a default `rad.properties` if it does not exist.
    pub fn load_or_create(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let is_toml = path.extension().is_some_and(|ext| ext == "toml");
        let raw = if path.exists() {
            let content = fs::read_to_string(path)?;
            if is_toml {
                if content
                    .trim_start_matches('\u{feff}')
                    .starts_with("# RadByte configuration")
                {
                    let parsed = read_proxy_properties(&content).map_err(|e| {
                        Error::InvalidString(format!("invalid {}: {e}", path.display()))
                    })?;
                    write_file_atomic(path, &write_proxy_toml(&parsed))?;
                    info!(path = %path.display(), "converted initial setup to proxy.toml");
                    parsed
                } else {
                    parse_proxy_toml(&content).map_err(|e| {
                        Error::InvalidString(format!("invalid {}: {e}", path.display()))
                    })?
                }
            } else {
                let parsed = read_proxy_properties(&content).map_err(|e| {
                    Error::InvalidString(format!("invalid {}: {e}", path.display()))
                })?;
                if !content.contains("# Network and status") {
                    let expanded = write_proxy_properties(&parsed).map_err(|e| {
                        Error::InvalidString(format!("invalid proxy defaults: {e}"))
                    })?;
                    write_file_atomic(path, &expanded)?;
                    info!(path = %path.display(), "expanded minimal proxy.properties with full settings");
                }
                parsed
            }
        } else if is_toml {
            let legacy = path.with_file_name("radproxy.toml");
            let cfg_file = if legacy.exists() {
                let content = fs::read_to_string(&legacy)?;
                toml::from_str::<ProxyConfigFile>(&content).map_err(|e| {
                    Error::InvalidString(format!("invalid {}: {e}", legacy.display()))
                })?
            } else {
                ProxyConfigFile::default()
            };
            write_file_atomic(path, &write_proxy_toml(&cfg_file))?;
            info!(path = %path.display(), "created proxy.toml");
            cfg_file
        } else {
            let legacy = path.with_file_name("radproxy.toml");
            let default_cfg = if legacy.exists() {
                let content = fs::read_to_string(&legacy)?;
                toml::from_str::<ProxyConfigFile>(&content).map_err(|e| {
                    Error::InvalidString(format!("invalid {}: {e}", legacy.display()))
                })?
            } else {
                ProxyConfigFile::default()
            };
            let props = write_proxy_properties(&default_cfg)
                .map_err(|e| Error::InvalidString(format!("invalid proxy defaults: {e}")))?;
            write_file_atomic(path, &props)?;
            info!(path = %path.display(), "created default rad.properties");
            default_cfg
        };

        if raw.config_version > CONFIG_VERSION {
            warn!(
                found = raw.config_version,
                supported = CONFIG_VERSION,
                "rad.toml uses a newer config_version than this build of RadProxy"
            );
        }

        let mut raw = raw;
        raw.hold.hold_on_join = raw.hold_on_join;
        if !raw.actionbar.is_empty() {
            raw.hold.status_actionbar = raw.actionbar.clone();
        }
        if path.exists()
            && raw.config_version < CONFIG_VERSION
            && path.extension().and_then(|e| e.to_str()) == Some("toml")
        {
            let bak_path = path.with_extension("toml.bak");
            if let Ok(existing) = fs::read_to_string(path) {
                // Backup/migration writes go through the same
                // owner-only (0600 on unix) atomic writer as every
                // other config write: the file may contain secrets.
                let _ = write_file_atomic(&bak_path, &existing);
            }
            raw.config_version = CONFIG_VERSION;
            let migrated = write_proxy_toml(&raw);
            let _ = write_file_atomic(path, &migrated);
            info!(path = %path.display(), backup = %bak_path.display(), "migrated proxy config to v{}", CONFIG_VERSION);
        }

        let base_addr: SocketAddr = raw
            .bind_addr
            .parse()
            .map_err(|e| Error::InvalidString(format!("invalid bind_addr: {e}")))?;
        let ip = match raw
            .server_ip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(ip_str) => ip_str
                .parse()
                .map_err(|e| Error::InvalidString(format!("invalid server_ip '{ip_str}': {e}")))?,
            None => base_addr.ip(),
        };
        let port = raw.server_port.unwrap_or_else(|| base_addr.port());
        let bind_addr = SocketAddr::new(ip, port);

        let mut servers = HashMap::with_capacity(raw.servers.len());
        for (name, addr_str) in raw.servers {
            let addr: SocketAddr = addr_str.parse().map_err(|e| {
                Error::InvalidString(format!("invalid address for server '{name}': {e}"))
            })?;
            servers.insert(name, addr);
        }

        let mut backend_addr = match raw.backend_addr {
            Some(addr) if !addr.trim().is_empty() => Some(
                addr.parse::<SocketAddr>()
                    .map_err(|e| Error::InvalidString(format!("invalid backend_addr: {e}")))?,
            ),
            _ => None,
        };

        if backend_addr.is_none()
            && let Some(ref default_name) = raw.default_server
        {
            backend_addr = Some(*servers.get(default_name).ok_or_else(|| {
                Error::InvalidString(format!(
                    "default_server '{default_name}' not found in [servers]"
                ))
            })?);
        }

        let mut forced_hosts = HashMap::with_capacity(raw.forced_hosts.len());
        for (host, server_name) in raw.forced_hosts {
            if !servers.contains_key(&server_name) {
                return Err(Error::InvalidString(format!(
                    "forced_hosts target '{server_name}' for '{host}' not found in [servers]"
                )));
            }
            forced_hosts.insert(
                host.trim().trim_end_matches('.').to_ascii_lowercase(),
                server_name,
            );
        }

        let mut banned_ips = HashSet::with_capacity(raw.banned_ips.len());
        for ip_str in raw.banned_ips {
            let ip: IpAddr = ip_str
                .parse()
                .map_err(|e| Error::InvalidString(format!("invalid banned_ips '{ip_str}': {e}")))?;
            banned_ips.insert(canonical_ip(ip));
        }

        let metrics_bind_addr = match raw.metrics_bind_addr {
            Some(addr) if !addr.trim().is_empty() => Some(
                addr.parse::<SocketAddr>()
                    .map_err(|e| Error::InvalidString(format!("invalid metrics_bind_addr: {e}")))?,
            ),
            _ => None,
        };
        let worker_threads = raw.worker_threads;
        if let Some(n) = worker_threads
            && !(1..=1024).contains(&n)
        {
            return Err(Error::InvalidString(format!(
                "invalid worker_threads {n}: expected 1..=1024"
            )));
        }
        let metrics_token = raw
            .metrics_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);

        let favicon = load_favicon(&raw.favicon_path);
        let motds = raw
            .motds
            .into_iter()
            .filter(|m| !m.trim().is_empty())
            .map(|m| TextComponent::text(m).color("aqua"))
            .collect();

        let restricted_servers = raw
            .restricted_servers
            .into_iter()
            .map(|(srv, users)| {
                (
                    srv,
                    users.into_iter().map(|u| u.to_ascii_lowercase()).collect(),
                )
            })
            .collect();

        let forwarding_secret = resolve_forwarding_secret(
            path,
            raw.forwarding_secret_file.as_deref(),
            &raw.forwarding_secret,
        )?;
        // Fail closed: trusting PROXY headers from any peer on a
        // non-loopback bind lets any remote client spoof its source
        // IP, defeating bans, per-IP limits, and forwarded identity.
        // Loopback binds (local reverse proxy only) keep working
        // with a warning below.
        if raw.haproxy_allow_untrusted && !bind_addr.ip().is_loopback() {
            return Err(Error::InvalidString(format!(
                "haproxy_allow_untrusted=true on a non-loopback bind ({bind_addr}) is unsafe: \
                 any client could spoof its source IP via a forged PROXY header. \
                 Bind to loopback, or list the real reverse proxies in \
                 haproxy_trusted_proxies and disable haproxy_allow_untrusted"
            )));
        }
        if raw.haproxy_allow_untrusted && raw.haproxy_trusted_proxies.is_empty() {
            warn!(
                "haproxy_allow_untrusted is enabled with no trusted proxies: \
                 any peer that can reach this bind can spoof its source IP \
                 (bans, rate limits, forwarded identity)"
            );
        }
        if let Some(metrics_addr) = &metrics_bind_addr
            && !metrics_addr.ip().is_loopback()
            && metrics_token.is_none()
        {
            warn!(
                addr = %metrics_addr,
                "metrics endpoint binds a non-loopback address without authentication (set metrics_token for Bearer auth)"
            );
        }
        // Plan 10.1: several legacy keys are still parsed (for
        // config compatibility) but nothing in this build reads
        // them. Warn-on-load when they are set away from their
        // defaults instead of silently ignoring the operator's
        // intent. Presence detection is necessarily
        // default-based: `notify_*` default to `true`, so only an
        // explicit `false` (a deviation) is detectable post-parse.
        {
            let mut unused: Vec<&str> = Vec::new();
            if !raw.discord_webhook_url.trim().is_empty() {
                unused.push("discord_webhook_url (Discord notifications are not implemented)");
            }
            if !raw.notify_backend_down {
                unused.push("notify_backend_down=false (no-op without Discord notifications)");
            }
            if !raw.notify_updates {
                unused.push("notify_updates=false (no-op without Discord notifications)");
            }
            if !raw.notify_rate_limit {
                unused.push("notify_rate_limit=false (no-op without Discord notifications)");
            }
            if raw.ping != PingConfig::default() {
                unused.push("[ping] section (status responses are built from the top-level motd/max_players/ping_passthrough settings)");
            }
            if raw.hold.keepalive_interval_seconds
                != HoldConfig::default().keepalive_interval_seconds
            {
                unused.push("hold.keepalive_interval_seconds (hold keepalive cadence is fixed)");
            }
            if !unused.is_empty() {
                warn!(
                    keys = ?unused,
                    "config keys below are parsed but not used by this build and will be ignored"
                );
            }
        }
        if matches!(
            raw.forwarding_mode,
            ForwardingMode::Modern | ForwardingMode::BungeeGuard
        ) && (forwarding_secret.is_empty()
            || forwarding_secret == b"change-me-radbyte-secret"
            || forwarding_secret.len() < 16)
        {
            return Err(Error::InvalidString(
                "forwarding secret must be set to a private value of at least 16 characters \
                 (the shipped placeholder is public and rejected)"
                    .to_owned(),
            ));
        }
        // Fail closed: in offline mode anyone can claim any username (and
        // therefore admin rights) without authentication. Refuse a public
        // bind with admins unless the operator explicitly acknowledged it.
        if !raw.online_mode
            && raw.admins.iter().any(|a| !a.trim().is_empty())
            && !bind_addr.ip().is_loopback()
        {
            if raw.allow_offline_admin_risk {
                warn!(
                    bind_addr = %bind_addr,
                    "online_mode=false with admins on a non-loopback bind: anyone who knows \
                     an admin username can take over the proxy (allow_offline_admin_risk=true)"
                );
            } else {
                return Err(Error::InvalidString(format!(
                    "online_mode=false with non-empty admins on a non-loopback bind ({bind_addr}) \
                     is unsafe: offline identity and admin rights come from the freely chosen \
                     username, so anyone who knows an admin's name can take over the proxy. \
                     Use online_mode=true, bind to loopback, remove admins, or set \
                     allow_offline_admin_risk=true only if this bind is protected by a trusted \
                     firewall/authenticating reverse proxy"
                )));
            }
        }

        Ok(Self {
            config_version: raw.config_version,
            bind_addr,
            backend_addr,
            servers,
            try_servers: raw.try_servers,
            forced_hosts,
            haproxy_protocol: raw.haproxy_protocol,
            haproxy_trusted_proxies: raw.haproxy_trusted_proxies.into_iter().collect(),
            haproxy_allow_untrusted: raw.haproxy_allow_untrusted,
            forwarding_mode: raw.forwarding_mode,
            forwarding_secret,
            online_mode: raw.online_mode,
            motd: TextComponent::text(raw.motd).color("aqua"),
            motds,
            favicon,
            max_players: raw.max_players,
            enforce_max_players: raw.enforce_max_players,
            ping_passthrough: raw.ping_passthrough,
            sample_players_in_ping: raw.sample_players_in_ping,
            handshake_timeout: Duration::from_millis(raw.handshake_timeout_ms),
            connect_timeout: Duration::from_millis(raw.connect_timeout_ms),
            max_packet_size: raw.max_packet_size.clamp(4096, 16 * 1024 * 1024),
            max_connections_per_ip: raw.max_connections_per_ip,
            rate_limit_per_sec: raw.rate_limit_per_sec,
            kick_existing_players: raw.kick_existing_players,
            whitelist_enabled: raw.whitelist_enabled,
            maintenance_mode: raw.maintenance_mode,
            maintenance_motd: raw.maintenance_motd,
            maintenance_kick_message: raw.maintenance_kick_message,
            discord_webhook_url: raw.discord_webhook_url,
            notify_backend_down: raw.notify_backend_down,
            notify_updates: raw.notify_updates,
            notify_rate_limit: raw.notify_rate_limit,
            restart_motd: raw.restart_motd,
            limbo_server: raw.limbo_server,
            limbo_after_secs: raw.limbo_after_secs,
            whitelist: raw
                .whitelist
                .into_iter()
                .map(|u| u.to_ascii_lowercase())
                .collect(),
            banned_players: raw
                .banned_players
                .into_iter()
                .map(|u| u.to_ascii_lowercase())
                .collect(),
            banned_ips,
            admins: raw
                .admins
                .into_iter()
                .map(|u| u.to_ascii_lowercase())
                .collect(),
            restricted_servers,
            metrics_bind_addr,
            metrics_token,
            worker_threads,
            log_player_connections: raw.log_player_connections,
            log_command_executions: raw.log_command_executions,
            radons_dir: raw.radons_dir,
            radonfigs_dir: raw.radonfigs_dir,
            load_balance_strategy: raw.load_balance_strategy,
            server_groups: raw.server_groups,
            bungeecord_messaging: raw.bungeecord_messaging,
            backend_privileged_actions: raw.backend_privileged_actions,
            proxy_brand: raw.proxy_brand.filter(|s| !s.trim().is_empty()),
            seamless_restart: raw.seamless_restart,
            seamless_restart_timeout_secs: raw.seamless_restart_timeout_secs.clamp(1, 300),
            seamless_restart_poll_ms: raw.seamless_restart_poll_ms.clamp(100, 5000),
            seamless_restart_freeze: raw.seamless_restart_freeze,
            seamless_restart_bossbar: raw.seamless_restart_bossbar,
            seamless_restart_message: if raw.seamless_restart_message.trim().is_empty() {
                default_seamless_restart_message()
            } else {
                raw.seamless_restart_message
            },
            reconnect_mode: raw.reconnect_mode,
            reconnect_transcript_max_bytes: raw.reconnect_transcript_max_bytes.clamp(4096, 262_144),
            transfer_on_restart: raw.transfer_on_restart,
            transfer_host: raw.transfer_host.filter(|s| !s.trim().is_empty()),
            transfer_port: raw.transfer_port.filter(|&p| p > 0),
            auto_return_from_fallback: raw.auto_return_from_fallback,
            read_timeout: (raw.read_timeout_ms > 0)
                .then(|| Duration::from_millis(raw.read_timeout_ms)),
            prevent_client_proxy_connections: raw.prevent_client_proxy_connections,
            announce_forge: raw.announce_forge,
            compression_threshold: raw.compression_threshold,
            compression_level: raw.compression_level,
            tcp_fast_open: raw.tcp_fast_open,
            query_enabled: raw.query_enabled,
            query_port: raw.query_port,
            query_map: if raw.query_map.trim().is_empty() {
                default_query_map()
            } else {
                raw.query_map
            },
            query_show_plugins: raw.query_show_plugins,
            hold: HoldConfig {
                max_hold_seconds: raw.hold.max_hold_seconds.min(600),
                ..raw.hold
            },
            ping: raw.ping,
            restart_disconnect_reasons: raw.restart_disconnect_reasons,
            hold_on_unexpected_eof: raw.hold_on_unexpected_eof,
        })
    }
}

fn load_favicon(path_str: &str) -> Option<Arc<str>> {
    let encoded = rad_core::load_favicon_data_uri(path_str);
    if encoded.is_some() {
        info!(path = %path_str, "loaded server favicon");
    }
    encoded.map(Arc::from)
}

fn parse_proxy_toml(raw: &str) -> std::result::Result<ProxyConfigFile, String> {
    let mut table: toml::Table = toml::from_str(raw).map_err(|e| e.to_string())?;
    for section in [
        "network",
        "forwarding",
        "status",
        "routing",
        "security",
        "logging",
        "restart",
        "query",
        "timeouts",
    ] {
        if let Some(toml::Value::Table(sub)) = table.remove(section) {
            for (k, v) in sub {
                table.insert(k, v);
            }
        }
    }
    if let Some(toml::Value::Table(servers)) = table.get_mut("servers") {
        for (name, val) in servers.iter_mut() {
            if let toml::Value::Table(ep) = val {
                let ip = ep
                    .get("ip")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| format!("servers.{name} missing string 'ip'"))?;
                let port = ep
                    .get("port")
                    .and_then(|v| v.as_integer())
                    .ok_or_else(|| format!("servers.{name} missing integer 'port'"))?;
                *val = toml::Value::String(format!("{ip}:{port}"));
            }
        }
    }
    toml::Value::Table(table)
        .try_into::<ProxyConfigFile>()
        .map_err(|e| e.to_string())
}

fn toml_str_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("{:?}", s)).collect();
    format!("[{}]", quoted.join(", "))
}

fn write_proxy_toml(file: &ProxyConfigFile) -> String {
    let base_addr: SocketAddr = file
        .bind_addr
        .parse()
        .unwrap_or_else(|_| "0.0.0.0:25565".parse().unwrap());
    let server_ip = file
        .server_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| base_addr.ip().to_string());
    let server_port = file.server_port.unwrap_or_else(|| base_addr.port());
    let forwarding = match file.forwarding_mode {
        ForwardingMode::None => "none",
        ForwardingMode::Legacy => "legacy",
        ForwardingMode::BungeeGuard => "bungeeguard",
        ForwardingMode::Modern => "modern",
    };
    let passthrough = match file.ping_passthrough {
        PingPassthroughMode::None => "none",
        PingPassthroughMode::Players => "players",
        PingPassthroughMode::Description => "description",
        PingPassthroughMode::All => "all",
    };
    let lb_strategy = match file.load_balance_strategy {
        LoadBalanceStrategy::LeastPlayers => "least_players",
        LoadBalanceStrategy::RoundRobin => "round_robin",
    };
    let reconnect_mode = match file.reconnect_mode {
        ReconnectMode::Seamless => "seamless",
        ReconnectMode::FastReconfigure => "fast_reconfigure",
    };

    let mut out = String::with_capacity(4096);
    // Top-level optional keys must precede the first [section] header,
    // otherwise TOML nests them under the previous table and they are lost
    // on reparse (metrics_token/metrics_bind_addr roundtrip bug).
    if let Some(ref metrics) = file.metrics_bind_addr {
        out.push_str(&format!("metrics_bind_addr = {metrics:?}\n"));
    } else {
        out.push_str(
            "# metrics_bind_addr = \"127.0.0.1:9100\"  # Optional Prometheus /metrics endpoint\n",
        );
    }
    if let Some(ref token) = file.metrics_token {
        out.push_str(&format!("metrics_token = {token:?}\n"));
    } else {
        out.push_str(
            "# metrics_token = \"...\"  # Optional Bearer token required on /metrics (Authorization: Bearer <token>)\n",
        );
    }
    if let Some(workers) = file.worker_threads {
        out.push_str(&format!("worker_threads = {workers}\n"));
    } else {
        out.push_str(
            "# worker_threads = 4  # Optional Unix rad-worker count override (default: cgroup CPU quota, min 2)\n",
        );
    }
    out.push_str(&format!(
        r#"# ==============================================================================
#  ____      _    ____  ____  ____   ___ __  ____   __
# |  _ \    / \  |  _ \|  _ \|  _ \ / _ \\ \/ /\ \ / /
# | |_) |  / _ \ | | | | |_) | |_) | | | |\  /  \ V /
# |  _ <  / ___ \| |_| |  __/|  _ <| |_| |/  \   | |
# |_| \_\/_/   \_\____/|_|   |_| \_\\___//_/\_\  |_|
#
# proxy.toml — RadProxy Configuration
# ==============================================================================

# Configuration schema version (do not change manually).
config_version = {config_version}

[network]
# IP address to listen on ("0.0.0.0" = all interfaces).
server_ip = {server_ip:?}
# Port the proxy listens on.
server_port = {server_port}
# Verify players with Mojang (true = licensed only, false = offline/cracked).
online_mode = {online_mode}
# Acknowledge offline-mode admin takeover risk (required to start with online_mode=false + admins on a non-loopback bind).
allow_offline_admin_risk = {allow_offline_admin_risk}
# Pass client IP to Mojang hasJoined to block VPN/proxy connections (when online_mode = true).
prevent_client_proxy_connections = {prevent_proxy}
# Parse HAProxy PROXY v1/v2 headers (for TCPShield / nginx / Cloudflare Spectrum).
haproxy_protocol = {haproxy_protocol}
haproxy_allow_untrusted = {haproxy_allow_untrusted}
haproxy_trusted_proxies = {haproxy_trusted}
# Enable TCP Fast Open on Linux listeners.
tcp_fast_open = {tcp_fast_open}

[forwarding]
# Player info forwarding to backend servers:
#   "none"        - No IP/UUID forwarding (backend must have online-mode=false)
#   "legacy"      - BungeeCord IP/UUID forwarding (best for 1.7.2 – 1.12.2)
#   "bungeeguard" - BungeeGuard token forwarding
#   "modern"      - Velocity Modern Forwarding (recommended for 1.13+ Paper/RadServer)
forwarding_mode = {forwarding:?}
# Shared secret for "modern" (Velocity) or "bungeeguard" forwarding.
forwarding_secret = {forwarding_secret:?}
"#,
        config_version = file.config_version,
        server_ip = server_ip,
        server_port = server_port,
        online_mode = file.online_mode,
        allow_offline_admin_risk = file.allow_offline_admin_risk,
        prevent_proxy = file.prevent_client_proxy_connections,
        haproxy_protocol = file.haproxy_protocol,
        haproxy_allow_untrusted = file.haproxy_allow_untrusted,
        haproxy_trusted = toml_str_list(
            &file
                .haproxy_trusted_proxies
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        ),
        tcp_fast_open = file.tcp_fast_open,
        forwarding = forwarding,
        forwarding_secret = file.forwarding_secret,
    ));

    if let Some(ref secret_file) = file.forwarding_secret_file {
        out.push_str(&format!("forwarding_secret_file = {secret_file:?}\n"));
    } else {
        out.push_str("# Optional path to an external secret file (overrides forwarding_secret if present):\n# forwarding_secret_file = \"forwarding.secret\"\n");
    }

    if let Some(ref brand) = file.proxy_brand {
        out.push_str(&format!(
            "proxy_brand = {brand:?}  # Custom F3 server brand\n"
        ));
    } else {
        out.push_str("# proxy_brand = \"RadProxy\"\n");
    }
    out.push_str(&format!(
        "bungeecord_messaging = {}  # Handle bungeecord:main plugin channel\n",
        file.bungeecord_messaging
    ));
    out.push_str(&format!(
        "backend_privileged_actions = {}  # Allow backend KickPlayer/broadcast Message/ConnectOther/Forward/ServerIp actions\n\n",
        file.backend_privileged_actions
    ));

    out.push_str(&format!(
        r#"[status]
motd = {motd:?}
# Rotating MOTDs (overrides motd when non-empty):
motds = {motds}
favicon_path = {favicon_path:?}
max_players = {max_players}
enforce_max_players = {enforce_max_players}  # Reject joins when online >= max_players (admins bypass)
# Ping passthrough from default backend: "none" | "players" | "description" | "all"
ping_passthrough = {passthrough:?}
sample_players_in_ping = {sample_players}  # Show online player names on hover
announce_forge = {announce_forge}          # Advertise Forge FML support in ping

[routing]
"#,
        motd = file.motd,
        motds = toml_str_list(&file.motds),
        favicon_path = file.favicon_path,
        max_players = file.max_players,
        enforce_max_players = file.enforce_max_players,
        passthrough = passthrough,
        sample_players = file.sample_players_in_ping,
        announce_forge = file.announce_forge,
    ));

    if let Some(ref backend) = file.backend_addr {
        out.push_str(&format!(
            "backend_addr = {backend:?}  # Direct backend (used if set)\n"
        ));
    } else {
        out.push_str("# backend_addr = \"127.0.0.1:25566\"  # Optional direct backend\n");
    }
    if let Some(ref def_srv) = file.default_server {
        out.push_str(&format!("default_server = {def_srv:?}\n"));
    } else {
        out.push_str("# default_server = \"lobby\"\n");
    }
    out.push_str(&format!(
        "try_servers = {}  # Fallback order on connect/kick\n",
        toml_str_list(&file.try_servers)
    ));
    out.push_str(&format!(
        "load_balance_strategy = {lb_strategy:?}  # \"least_players\" | \"round_robin\"\n\n"
    ));

    if file.servers.is_empty() {
        out.push_str(
            "# Add backend servers as [servers.<name>] with ip and port (or use `addserver <name> <ip> <port>`):\n# [servers.lobby]\n# ip = \"127.0.0.1\"\n# port = 25567\n\n",
        );
    } else {
        let mut keys: Vec<_> = file.servers.keys().collect();
        keys.sort();
        for k in keys {
            if let Some(v) = file.servers.get(k) {
                if let Ok(sock) = v.parse::<SocketAddr>() {
                    out.push_str(&format!(
                        "[servers.{k}]\nip = {:?}\nport = {}\n\n",
                        sock.ip().to_string(),
                        sock.port()
                    ));
                } else {
                    out.push_str(&format!("[servers]\n{k} = {v:?}\n\n"));
                }
            }
        }
    }

    out.push_str("[server_groups]\n");
    if file.server_groups.is_empty() {
        out.push_str("# hub = [\"lobby-1\", \"lobby-2\"]\n");
    } else {
        let mut keys: Vec<_> = file.server_groups.keys().collect();
        keys.sort();
        for k in keys {
            if let Some(v) = file.server_groups.get(k) {
                out.push_str(&format!("{k} = {}\n", toml_str_list(v)));
            }
        }
    }

    out.push_str("\n[forced_hosts]\n");
    if file.forced_hosts.is_empty() {
        out.push_str("# \"play.example.com\" = \"lobby\"\n");
    } else {
        let mut keys: Vec<_> = file.forced_hosts.keys().collect();
        keys.sort();
        for k in keys {
            if let Some(v) = file.forced_hosts.get(k) {
                out.push_str(&format!("{k:?} = {v:?}\n"));
            }
        }
    }

    out.push_str("\n[restricted_servers]\n");
    if file.restricted_servers.is_empty() {
        out.push_str("# staff = [\"AdminName\"]\n");
    } else {
        let mut keys: Vec<_> = file.restricted_servers.keys().collect();
        keys.sort();
        for k in keys {
            if let Some(v) = file.restricted_servers.get(k) {
                out.push_str(&format!("{k} = {}\n", toml_str_list(v)));
            }
        }
    }

    out.push_str(&format!(
        r#"
[security]
whitelist_enabled = {whitelist_enabled}
whitelist = {whitelist}
banned_players = {banned_players}
banned_ips = {banned_ips}
# Admins can run /send, /alert, /find, /kick, /radproxy and bypass whitelist/limits.
admins = {admins}
max_connections_per_ip = {max_connections_per_ip}
rate_limit_per_sec = {rate_limit_per_sec}
kick_existing_players = {kick_existing_players}

[logging]
log_player_connections = {log_player_connections}
log_command_executions = {log_command_executions}
"#,
        whitelist_enabled = file.whitelist_enabled,
        whitelist = toml_str_list(&file.whitelist),
        banned_players = toml_str_list(&file.banned_players),
        banned_ips = toml_str_list(&file.banned_ips),
        admins = toml_str_list(&file.admins),
        max_connections_per_ip = file.max_connections_per_ip,
        rate_limit_per_sec = file.rate_limit_per_sec,
        kick_existing_players = file.kick_existing_players,
        log_player_connections = file.log_player_connections,
        log_command_executions = file.log_command_executions,
    ));

    out.push_str(&format!(
        "radons_dir = {:?}\nradonfigs_dir = {:?}\n\n",
        file.radons_dir, file.radonfigs_dir
    ));

    out.push_str(&format!(
        r#"[restart]
# Hold players in-world and reconnect automatically when a backend restarts (1.20.2+).
enabled = {seamless_restart}
hold_on_join = {hold_on_join}
timeout_secs = {seamless_restart_timeout_secs}
poll_interval_ms = {seamless_restart_poll_ms}
freeze_player = {seamless_restart_freeze}
show_bossbar = {seamless_restart_bossbar}
message = {seamless_restart_message:?}
# Backend reconnect mode: "seamless" | "fast_reconfigure"
reconnect_mode = {reconnect_mode:?}
reconnect_transcript_max_bytes = {reconnect_transcript_max_bytes}
actionbar = {actionbar:?}
transfer_on_restart = {transfer_on_restart}
auto_return_from_fallback = {auto_return_from_fallback}
{transfer_host_line}{transfer_port_line}
[query]
query_enabled = {query_enabled}
query_port = {query_port}
query_map = {query_map:?}
query_show_plugins = {query_show_plugins}

[timeouts]
handshake_timeout_ms = {handshake_timeout_ms}
connect_timeout_ms = {connect_timeout_ms}
read_timeout_ms = {read_timeout_ms}        # Idle read timeout in Play/Config (0 = disabled)
compression_threshold = {compression_threshold}  # 256 = default; -1 = inherit from backend
compression_level = {compression_level}          # -1 = default, 0..=9
max_packet_size = {max_packet_size}
"#,
        seamless_restart = file.seamless_restart,
        hold_on_join = file.hold_on_join,
        seamless_restart_timeout_secs = file.seamless_restart_timeout_secs,
        seamless_restart_poll_ms = file.seamless_restart_poll_ms,
        seamless_restart_freeze = file.seamless_restart_freeze,
        seamless_restart_bossbar = file.seamless_restart_bossbar,
        seamless_restart_message = file.seamless_restart_message,
        reconnect_mode = reconnect_mode,
        reconnect_transcript_max_bytes = file.reconnect_transcript_max_bytes,
        actionbar = file.actionbar,
        transfer_on_restart = file.transfer_on_restart,
        auto_return_from_fallback = file.auto_return_from_fallback,
        transfer_host_line = file
            .transfer_host
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(
                || "# transfer_host = \"play.example.com\"\n".to_owned(),
                |h| format!("transfer_host = {h:?}\n"),
            ),
        transfer_port_line = file.transfer_port.map_or_else(
            || "# transfer_port = 25565\n".to_owned(),
            |p| format!("transfer_port = {p}\n"),
        ),
        query_enabled = file.query_enabled,
        query_port = file.query_port,
        query_map = file.query_map,
        query_show_plugins = file.query_show_plugins,
        handshake_timeout_ms = file.handshake_timeout_ms,
        connect_timeout_ms = file.connect_timeout_ms,
        read_timeout_ms = file.read_timeout_ms,
        compression_threshold = file.compression_threshold,
        compression_level = file.compression_level,
        max_packet_size = file.max_packet_size,
    ));

    out
}

/// Serializes config read-modify-write cycles and proxy reloads so
/// concurrent admin commands cannot lose each other's updates and a
/// reload never observes a half-written file.
pub(crate) static CONFIG_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Writes `content` to a temp sibling, syncs it, then renames over
/// `path` (atomic replace on the same filesystem).
fn write_file_atomic(path: &Path, content: &str) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    {
        let mut file = fs::File::create(&tmp)?;
        // The written config may contain secrets (forwarding secret,
        // webhook URL); keep the temp (and thus the renamed file)
        // owner-only on unix, mirroring `write_secret_file` (plan §1.6).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(())
}

fn modify_proxy_config(
    config_path: &str,
    mutator: impl FnOnce(&mut ProxyConfigFile) -> bool,
) -> Result<bool> {
    let _write_guard = CONFIG_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = Path::new(config_path);
    let is_toml = path.extension().is_some_and(|ext| ext == "toml");
    let content = fs::read_to_string(path)?;
    let mut file = if is_toml {
        parse_proxy_toml(&content)
            .map_err(|e| Error::InvalidString(format!("invalid {}: {e}", path.display())))?
    } else {
        read_proxy_properties(&content)
            .map_err(|e| Error::InvalidString(format!("invalid {}: {e}", path.display())))?
    };

    let changed = mutator(&mut file);
    if changed {
        if is_toml {
            write_file_atomic(path, &write_proxy_toml(&file))?;
        } else {
            let props = write_proxy_properties(&file)
                .map_err(|e| Error::InvalidString(format!("invalid proxy config: {e}")))?;
            write_file_atomic(path, &props)?;
        }
    }
    Ok(changed)
}

fn mutate_ci_list(list: &mut Vec<String>, entry: &str, add: bool) -> bool {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return false;
    }
    if add {
        if list.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
            return false;
        }
        list.push(trimmed.to_owned());
        true
    } else {
        let before = list.len();
        list.retain(|x| !x.eq_ignore_ascii_case(trimmed));
        list.len() != before
    }
}

/// Adds, updates, or removes a named backend server in `proxy.toml` or `proxy.properties`.
///
/// Returns `Ok(true)` if the server existed (on remove) or was updated/added.
pub fn upsert_proxy_server(
    config_path: &str,
    name: &str,
    addr: Option<SocketAddr>,
) -> Result<bool> {
    modify_proxy_config(config_path, |file| match addr {
        Some(a) => {
            file.servers.insert(name.to_owned(), a.to_string());
            if !file.try_servers.iter().any(|s| s == name) {
                file.try_servers.push(name.to_owned());
            }
            true
        }
        None => {
            let removed = file.servers.remove(name).is_some();
            file.try_servers.retain(|s| s != name);
            if file.default_server.as_deref() == Some(name) {
                file.default_server = file.try_servers.first().cloned();
            }
            removed
        }
    })
}

/// Adds or removes a player username from `banned_players` in the proxy config.
pub fn set_player_ban(config_path: &str, player: &str, ban: bool) -> Result<bool> {
    modify_proxy_config(config_path, |file| {
        mutate_ci_list(&mut file.banned_players, player, ban)
    })
}

/// Canonicalizes an IP for ban-list storage/comparison and per-IP rate
/// limiting: IPv4-mapped IPv6 addresses fold to their IPv4 form (peers
/// accepted on a dual-stack socket surface as mapped v6), and native
/// IPv6 addresses fold to their /64 network address so rotation within
/// one customer /64 shares bans and rate-limit buckets. IPv4 unchanged.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let octets = v6.octets();
                let mut network = [0u8; 16];
                network[..8].copy_from_slice(&octets[..8]);
                IpAddr::V6(std::net::Ipv6Addr::from(network))
            }
        },
        v4 => v4,
    }
}

/// Adds or removes an IP address from `banned_ips` in the proxy config.
/// The address is parsed and canonicalized first — an invalid IP must
/// never be written into the config (every later load would reject it).
pub fn set_ip_ban(config_path: &str, ip: &str, ban: bool) -> Result<bool> {
    let canonical: IpAddr = ip
        .trim()
        .parse()
        .map_err(|_| Error::InvalidString(format!("invalid IP address '{ip}'")))?;
    let canonical = canonical_ip(canonical).to_string();
    modify_proxy_config(config_path, |file| {
        // Canonicalize pre-existing entries so mapped/unmapped spellings
        // of the same address don't duplicate or hide each other.
        for entry in &mut file.banned_ips {
            if let Ok(parsed) = entry.parse::<IpAddr>() {
                *entry = canonical_ip(parsed).to_string();
            }
        }
        mutate_ci_list(&mut file.banned_ips, &canonical, ban)
    })
}

fn default_restart_motd() -> String {
    "§e⟳ Сервер перезавантажується... Заходьте, ми збережемо вашу чергу!".to_owned()
}

const fn default_limbo_after_secs() -> u64 {
    20
}

fn default_maintenance_motd() -> String {
    "§c§lТехнічні роботи §8• §7Повернемося зовсім скоро".to_owned()
}

fn default_maintenance_kick_message() -> String {
    "§cСервер на технічних роботах. Повернемося зовсім скоро!".to_owned()
}

/// Toggles `maintenance_mode` in the proxy config.
pub fn set_maintenance_mode(config_path: &str, enabled: bool) -> Result<bool> {
    modify_proxy_config(config_path, |file| {
        if file.maintenance_mode == enabled {
            false
        } else {
            file.maintenance_mode = enabled;
            true
        }
    })
}

/// Toggles `whitelist_enabled` in the proxy config.
pub fn set_whitelist_enabled(config_path: &str, enabled: bool) -> Result<bool> {
    modify_proxy_config(config_path, |file| {
        if file.whitelist_enabled == enabled {
            false
        } else {
            file.whitelist_enabled = enabled;
            true
        }
    })
}

/// Adds or removes a player username from `whitelist` in the proxy config.
pub fn set_whitelist_player(config_path: &str, player: &str, add: bool) -> Result<bool> {
    modify_proxy_config(config_path, |file| {
        mutate_ci_list(&mut file.whitelist, player, add)
    })
}

fn write_proxy_properties(file: &ProxyConfigFile) -> std::result::Result<String, String> {
    let addr: SocketAddr = file
        .bind_addr
        .parse()
        .map_err(|e| format!("invalid bind_addr '{}': {e}", file.bind_addr))?;
    let forwarding = match file.forwarding_mode {
        ForwardingMode::None => "none",
        ForwardingMode::Legacy => "legacy",
        ForwardingMode::BungeeGuard => "bungeeguard",
        ForwardingMode::Modern => "modern",
    };
    let passthrough = match file.ping_passthrough {
        PingPassthroughMode::None => "none",
        PingPassthroughMode::Players => "players",
        PingPassthroughMode::Description => "description",
        PingPassthroughMode::All => "all",
    };
    let lb_strategy = match file.load_balance_strategy {
        LoadBalanceStrategy::LeastPlayers => "least_players",
        LoadBalanceStrategy::RoundRobin => "round_robin",
    };
    let reconnect_mode = match file.reconnect_mode {
        ReconnectMode::Seamless => "seamless",
        ReconnectMode::FastReconfigure => "fast_reconfigure",
    };

    let mut out = String::new();
    out.push_str("# RadProxy Configuration (Velocity-style version passthrough)\n");
    out.push_str(&format!("config-version={}\n\n", file.config_version));
    out.push_str("# Network and status\n");
    out.push_str(&format!("server-ip={}\n", addr.ip()));
    out.push_str(&format!("server-port={}\n", addr.port()));
    out.push_str(&format!("online-mode={}\n", file.online_mode));
    out.push_str(&format!(
        "allow-offline-admin-risk={}\n",
        file.allow_offline_admin_risk
    ));
    out.push_str(&format!("haproxy-protocol={}\n", file.haproxy_protocol));
    out.push_str(&format!(
        "haproxy-allow-untrusted={}\n",
        file.haproxy_allow_untrusted
    ));
    if file.haproxy_trusted_proxies.is_empty() {
        out.push_str("# haproxy-trusted-proxies=127.0.0.1,10.0.0.1\n");
    } else {
        let ips: Vec<String> = file
            .haproxy_trusted_proxies
            .iter()
            .map(ToString::to_string)
            .collect();
        out.push_str(&format!("haproxy-trusted-proxies={}\n", ips.join(",")));
    }
    out.push_str(&format!("motd={}\n", file.motd));
    if file.motds.is_empty() {
        out.push_str("# motds=Line 1|Line 2\n");
    } else {
        out.push_str(&format!("motds={}\n", file.motds.join("|")));
    }
    out.push_str(&format!("max-players={}\n", file.max_players));
    out.push_str(&format!(
        "enforce-max-players={}\n",
        file.enforce_max_players
    ));
    out.push_str(&format!("ping-passthrough={passthrough}\n"));
    out.push_str(&format!(
        "sample-players-in-ping={}\n",
        file.sample_players_in_ping
    ));
    out.push_str(&format!("favicon-path={}\n\n", file.favicon_path));

    out.push_str("# Proxy forwarding and plugin channels\n");
    out.push_str(&format!("forwarding-mode={forwarding}\n"));
    out.push_str(&format!("forwarding-secret={}\n", file.forwarding_secret));
    if let Some(ref secret_file) = file.forwarding_secret_file {
        out.push_str(&format!("forwarding-secret-file={secret_file}\n"));
    } else {
        out.push_str("# forwarding-secret-file=forwarding.secret\n");
    }
    out.push_str(&format!("announce-forge={}\n", file.announce_forge));
    out.push_str(&format!(
        "prevent-client-proxy-connections={}\n",
        file.prevent_client_proxy_connections
    ));
    out.push_str(&format!(
        "compression-threshold={}\n",
        file.compression_threshold
    ));
    out.push_str(&format!("compression-level={}\n", file.compression_level));
    out.push_str(&format!("tcp-fast-open={}\n", file.tcp_fast_open));
    if let Some(ref brand) = file.proxy_brand {
        out.push_str(&format!("proxy-brand={brand}\n"));
    } else {
        out.push_str("# proxy-brand=RadProxy\n");
    }
    out.push_str(&format!(
        "bungeecord-messaging={}\n",
        file.bungeecord_messaging
    ));
    out.push_str(&format!(
        "backend-privileged-actions={}\n\n",
        file.backend_privileged_actions
    ));

    out.push_str("# Security and rate limits\n");
    out.push_str(&format!(
        "handshake-timeout-ms={}\n",
        file.handshake_timeout_ms
    ));
    out.push_str(&format!("connect-timeout-ms={}\n", file.connect_timeout_ms));
    out.push_str(&format!("read-timeout-ms={}\n", file.read_timeout_ms));
    out.push_str(&format!("max-packet-size={}\n", file.max_packet_size));
    out.push_str(&format!(
        "max-connections-per-ip={}\n",
        file.max_connections_per_ip
    ));
    out.push_str(&format!("rate-limit-per-sec={}\n", file.rate_limit_per_sec));
    out.push_str(&format!(
        "kick-existing-players={}\n",
        file.kick_existing_players
    ));
    out.push_str(&format!("white-list={}\n", file.whitelist_enabled));
    if file.whitelist.is_empty() {
        out.push_str("# whitelist=PlayerOne,PlayerTwo\n");
    } else {
        out.push_str(&format!("whitelist={}\n", file.whitelist.join(",")));
    }
    if file.banned_players.is_empty() {
        out.push_str("# banned-players=Griefer\n");
    } else {
        out.push_str(&format!(
            "banned-players={}\n",
            file.banned_players.join(",")
        ));
    }
    if file.banned_ips.is_empty() {
        out.push_str("# banned-ips=1.2.3.4\n");
    } else {
        out.push_str(&format!("banned-ips={}\n", file.banned_ips.join(",")));
    }
    if file.admins.is_empty() {
        out.push_str("# admins=OwnerName\n");
    } else {
        out.push_str(&format!("admins={}\n", file.admins.join(",")));
    }
    out.push('\n');

    out.push_str("# Routing and backend servers\n");
    if let Some(ref backend) = file.backend_addr {
        out.push_str(&format!("backend-addr={backend}\n"));
    }
    if let Some(ref def_srv) = file.default_server {
        out.push_str(&format!("default-server={def_srv}\n"));
    }
    if !file.try_servers.is_empty() {
        out.push_str(&format!("try-servers={}\n", file.try_servers.join(",")));
    }
    out.push_str(&format!("load-balance-strategy={lb_strategy}\n"));
    let mut server_keys: Vec<_> = file.servers.keys().collect();
    server_keys.sort();
    for k in server_keys {
        if let Some(v) = file.servers.get(k) {
            out.push_str(&format!("server.{k}={v}\n"));
        }
    }
    if file.forced_hosts.is_empty() {
        out.push_str("# forced-host.play.example.com=lobby\n");
    } else {
        let mut fh_keys: Vec<_> = file.forced_hosts.keys().collect();
        fh_keys.sort();
        for k in fh_keys {
            if let Some(v) = file.forced_hosts.get(k) {
                out.push_str(&format!("forced-host.{k}={v}\n"));
            }
        }
    }
    if file.server_groups.is_empty() {
        out.push_str("# server-group.hub=lobby,survival\n");
    } else {
        let mut sg_keys: Vec<_> = file.server_groups.keys().collect();
        sg_keys.sort();
        for k in sg_keys {
            if let Some(v) = file.server_groups.get(k) {
                out.push_str(&format!("server-group.{k}={}\n", v.join(",")));
            }
        }
    }
    if file.restricted_servers.is_empty() {
        out.push_str("# restricted-server.staff=AdminOne,AdminTwo\n");
    } else {
        let mut rs_keys: Vec<_> = file.restricted_servers.keys().collect();
        rs_keys.sort();
        for k in rs_keys {
            if let Some(v) = file.restricted_servers.get(k) {
                out.push_str(&format!("restricted-server.{k}={}\n", v.join(",")));
            }
        }
    }
    out.push('\n');

    out.push_str("# Observability and Plugins (Radons)\n");
    if let Some(ref metrics) = file.metrics_bind_addr {
        out.push_str(&format!("metrics-bind-addr={metrics}\n"));
    } else {
        out.push_str("# metrics-bind-addr=127.0.0.1:9100\n");
    }
    if let Some(ref token) = file.metrics_token {
        out.push_str(&format!("metrics-token={token}\n"));
    } else {
        out.push_str("# metrics-token=...  # Optional Bearer token required on /metrics\n");
    }
    if let Some(workers) = file.worker_threads {
        out.push_str(&format!("worker-threads={workers}\n"));
    } else {
        out.push_str(
            "# worker-threads=4  # Optional Unix worker count (default: cgroup CPU quota, min 2)\n",
        );
    }
    out.push_str(&format!(
        "log-player-connections={}\n",
        file.log_player_connections
    ));
    out.push_str(&format!(
        "log-command-executions={}\n",
        file.log_command_executions
    ));
    out.push_str(&format!("radons-dir={}\n", file.radons_dir));
    out.push_str(&format!("radonfigs-dir={}\n", file.radonfigs_dir));
    out.push_str(&format!("seamless-restart={}\n", file.seamless_restart));
    out.push_str(&format!(
        "seamless-restart-timeout-secs={}\n",
        file.seamless_restart_timeout_secs
    ));
    out.push_str(&format!(
        "seamless-restart-poll-ms={}\n",
        file.seamless_restart_poll_ms
    ));
    out.push_str(&format!(
        "seamless-restart-freeze={}\n",
        file.seamless_restart_freeze
    ));
    out.push_str(&format!(
        "seamless-restart-bossbar={}\n",
        file.seamless_restart_bossbar
    ));
    out.push_str(&format!(
        "seamless-restart-message={}\n",
        file.seamless_restart_message
    ));
    out.push_str(&format!("reconnect-mode={reconnect_mode}\n"));
    out.push_str(&format!(
        "reconnect-transcript-max-bytes={}\n",
        file.reconnect_transcript_max_bytes
    ));
    out.push('\n');

    out.push_str("# GameSpy4 UDP Query\n");
    out.push_str(&format!("query-enabled={}\n", file.query_enabled));
    out.push_str(&format!("query-port={}\n", file.query_port));
    out.push_str(&format!("query-map={}\n", file.query_map));
    out.push_str(&format!("query-show-plugins={}\n", file.query_show_plugins));
    Ok(out)
}

fn parse_csv_list(val: &str) -> Vec<String> {
    val.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn read_proxy_properties(raw: &str) -> std::result::Result<ProxyConfigFile, String> {
    let mut cfg = ProxyConfigFile::default();
    let mut servers_overridden = false;
    let mut server_ip: Option<String> = None;
    let mut server_port: Option<u16> = None;
    let mut explicit_bind: Option<String> = None;

    for (idx, line) in raw.lines().enumerate() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let (raw_key, raw_val) = line
            .split_once('=')
            .ok_or_else(|| format!("line {}: expected key=value", idx + 1))?;
        let raw_key = raw_key.trim();
        let val = raw_val.trim().trim_matches('"');

        if let Some(srv_name) = raw_key
            .strip_prefix("server.")
            .or_else(|| raw_key.strip_prefix("servers."))
        {
            if !servers_overridden {
                cfg.servers.clear();
                servers_overridden = true;
            }
            cfg.servers
                .insert(srv_name.trim().to_owned(), val.to_owned());
            continue;
        }
        if let Some(grp_name) = raw_key
            .strip_prefix("server-group.")
            .or_else(|| raw_key.strip_prefix("server_groups."))
        {
            cfg.server_groups
                .insert(grp_name.trim().to_owned(), parse_csv_list(val));
            continue;
        }
        if let Some(host_name) = raw_key
            .strip_prefix("forced-host.")
            .or_else(|| raw_key.strip_prefix("forced_hosts."))
        {
            cfg.forced_hosts
                .insert(host_name.trim().to_owned(), val.to_owned());
            continue;
        }
        if let Some(res_name) = raw_key
            .strip_prefix("restricted-server.")
            .or_else(|| raw_key.strip_prefix("restricted_servers."))
        {
            cfg.restricted_servers
                .insert(res_name.trim().to_owned(), parse_csv_list(val));
            continue;
        }

        let key = raw_key.replace('_', "-").to_ascii_lowercase();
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
            "backend-addr" => {
                cfg.backend_addr = if val.is_empty() {
                    None
                } else {
                    Some(val.to_owned())
                };
            }
            "default-server" => {
                cfg.default_server = if val.is_empty() {
                    None
                } else {
                    Some(val.to_owned())
                };
            }
            "try-servers" => {
                cfg.try_servers = parse_csv_list(val);
            }
            "haproxy-protocol" => {
                cfg.haproxy_protocol = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid haproxy-protocol", idx + 1))?;
            }
            "haproxy-trusted-proxies" => {
                let mut ips = Vec::new();
                for item in parse_csv_list(val) {
                    let ip: IpAddr = item.parse().map_err(|e| {
                        format!(
                            "line {}: invalid haproxy-trusted-proxies IP '{item}': {e}",
                            idx + 1
                        )
                    })?;
                    ips.push(ip);
                }
                cfg.haproxy_trusted_proxies = ips;
            }
            "haproxy-allow-untrusted" => {
                cfg.haproxy_allow_untrusted = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid haproxy-allow-untrusted", idx + 1))?;
            }
            "forwarding-mode" => {
                cfg.forwarding_mode = match val.to_ascii_lowercase().as_str() {
                    "none" => ForwardingMode::None,
                    "legacy" => ForwardingMode::Legacy,
                    "bungeeguard" => ForwardingMode::BungeeGuard,
                    "modern" => ForwardingMode::Modern,
                    _ => {
                        return Err(format!("line {}: invalid forwarding-mode '{val}'", idx + 1));
                    }
                };
            }
            "forwarding-secret" => cfg.forwarding_secret = val.to_owned(),
            "online-mode" => {
                cfg.online_mode = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid online-mode", idx + 1))?;
            }
            "allow-offline-admin-risk" => {
                cfg.allow_offline_admin_risk = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid allow-offline-admin-risk", idx + 1))?;
            }
            "motd" => cfg.motd = val.to_owned(),
            "motds" => {
                cfg.motds = val
                    .split('|')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "favicon-path" => cfg.favicon_path = val.to_owned(),
            "max-players" => {
                cfg.max_players = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid max-players", idx + 1))?;
            }
            "enforce-max-players" => {
                cfg.enforce_max_players = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid enforce-max-players", idx + 1))?;
            }
            "ping-passthrough" => {
                cfg.ping_passthrough = match val.to_ascii_lowercase().as_str() {
                    "none" => PingPassthroughMode::None,
                    "players" => PingPassthroughMode::Players,
                    "description" => PingPassthroughMode::Description,
                    "all" => PingPassthroughMode::All,
                    _ => {
                        return Err(format!(
                            "line {}: invalid ping-passthrough '{val}'",
                            idx + 1
                        ));
                    }
                };
            }
            "sample-players-in-ping" => {
                cfg.sample_players_in_ping = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid sample-players-in-ping", idx + 1))?;
            }
            "handshake-timeout-ms" => {
                cfg.handshake_timeout_ms = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid handshake-timeout-ms", idx + 1))?;
            }
            "connect-timeout-ms" => {
                cfg.connect_timeout_ms = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid connect-timeout-ms", idx + 1))?;
            }
            "max-packet-size" => {
                cfg.max_packet_size = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid max-packet-size", idx + 1))?;
            }
            "max-connections-per-ip" => {
                cfg.max_connections_per_ip = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid max-connections-per-ip", idx + 1))?;
            }
            "rate-limit-per-sec" => {
                cfg.rate_limit_per_sec = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid rate-limit-per-sec", idx + 1))?;
            }
            "kick-existing-players" => {
                cfg.kick_existing_players = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid kick-existing-players", idx + 1))?;
            }
            "white-list" | "whitelist-enabled" => {
                cfg.whitelist_enabled = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid white-list", idx + 1))?;
            }
            "whitelist" => cfg.whitelist = parse_csv_list(val),
            "banned-players" => cfg.banned_players = parse_csv_list(val),
            "banned-ips" => cfg.banned_ips = parse_csv_list(val),
            "admins" => cfg.admins = parse_csv_list(val),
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
            "worker-threads" => {
                cfg.worker_threads = if val.is_empty() {
                    None
                } else {
                    Some(
                        val.parse()
                            .map_err(|_| format!("line {}: invalid worker-threads", idx + 1))?,
                    )
                };
            }
            "log-player-connections" => {
                cfg.log_player_connections = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid log-player-connections", idx + 1))?;
            }
            "log-command-executions" => {
                cfg.log_command_executions = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid log-command-executions", idx + 1))?;
            }
            "radons-dir" => cfg.radons_dir = val.to_owned(),
            "radonfigs-dir" => cfg.radonfigs_dir = val.to_owned(),
            "load-balance-strategy" => {
                cfg.load_balance_strategy = match val.to_ascii_lowercase().as_str() {
                    "least_players" | "least-players" => LoadBalanceStrategy::LeastPlayers,
                    "round_robin" | "round-robin" => LoadBalanceStrategy::RoundRobin,
                    _ => {
                        return Err(format!(
                            "line {}: invalid load-balance-strategy '{val}'",
                            idx + 1
                        ));
                    }
                };
            }
            "bungeecord-messaging" => {
                cfg.bungeecord_messaging = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid bungeecord-messaging", idx + 1))?;
            }
            "backend-privileged-actions" => {
                cfg.backend_privileged_actions = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid backend-privileged-actions", idx + 1))?;
            }
            "proxy-brand" => {
                cfg.proxy_brand = if val.is_empty() {
                    None
                } else {
                    Some(val.to_owned())
                };
            }
            "seamless-restart" => {
                cfg.seamless_restart = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid seamless-restart", idx + 1))?;
            }
            "seamless-restart-timeout-secs" => {
                cfg.seamless_restart_timeout_secs = val.parse().map_err(|_| {
                    format!("line {}: invalid seamless-restart-timeout-secs", idx + 1)
                })?;
            }
            "seamless-restart-poll-ms" => {
                cfg.seamless_restart_poll_ms = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid seamless-restart-poll-ms", idx + 1))?;
            }
            "seamless-restart-freeze" => {
                cfg.seamless_restart_freeze = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid seamless-restart-freeze", idx + 1))?;
            }
            "seamless-restart-bossbar" => {
                cfg.seamless_restart_bossbar = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid seamless-restart-bossbar", idx + 1))?;
            }
            "seamless-restart-message" => {
                cfg.seamless_restart_message = val.to_owned();
            }
            "reconnect-mode" => {
                cfg.reconnect_mode = match val.to_ascii_lowercase().as_str() {
                    "seamless" => ReconnectMode::Seamless,
                    "fast_reconfigure" | "fast-reconfigure" => ReconnectMode::FastReconfigure,
                    _ => {
                        return Err(format!("line {}: invalid reconnect-mode '{val}'", idx + 1));
                    }
                };
            }
            "reconnect-transcript-max-bytes" => {
                cfg.reconnect_transcript_max_bytes = val.parse().map_err(|_| {
                    format!("line {}: invalid reconnect-transcript-max-bytes", idx + 1)
                })?;
            }
            "forwarding-secret-file" => {
                cfg.forwarding_secret_file = (!val.is_empty()).then(|| val.to_owned());
            }
            "read-timeout-ms" => {
                cfg.read_timeout_ms = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid read-timeout-ms", idx + 1))?;
            }
            "prevent-client-proxy-connections" => {
                cfg.prevent_client_proxy_connections = val.parse().map_err(|_| {
                    format!("line {}: invalid prevent-client-proxy-connections", idx + 1)
                })?;
            }
            "announce-forge" => {
                cfg.announce_forge = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid announce-forge", idx + 1))?;
            }
            "compression-threshold" => {
                cfg.compression_threshold = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid compression-threshold", idx + 1))?;
            }
            "compression-level" => {
                cfg.compression_level = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid compression-level", idx + 1))?;
            }
            "tcp-fast-open" => {
                cfg.tcp_fast_open = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid tcp-fast-open", idx + 1))?;
            }
            "query-enabled" => {
                cfg.query_enabled = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid query-enabled", idx + 1))?;
            }
            "query-port" => {
                cfg.query_port = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid query-port", idx + 1))?;
            }
            "query-map" => {
                cfg.query_map = val.to_owned();
            }
            "query-show-plugins" => {
                cfg.query_show_plugins = val
                    .parse()
                    .map_err(|_| format!("line {}: invalid query-show-plugins", idx + 1))?;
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
            .unwrap_or_else(|_| "0.0.0.0:25565".parse().unwrap());
        let ip = server_ip
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_addr.ip().to_string());
        let port = server_port.unwrap_or_else(|| default_addr.port());
        cfg.bind_addr = format!("{ip}:{port}");
    }

    Ok(cfg)
}

/// Writes a generated forwarding-secret file with owner-only
/// permissions where the platform supports them.
fn write_secret_file(path: &Path, secret: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(secret.as_bytes())?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, secret)?;
        Ok(())
    }
}

fn resolve_forwarding_secret(
    config_path: &Path,
    secret_file: Option<&str>,
    inline_secret: &str,
) -> Result<Vec<u8>> {
    if let Some(rel) = secret_file.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = Path::new(rel);
        let resolved = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            config_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .join(candidate)
        };
        if resolved.exists() {
            let content = fs::read_to_string(&resolved)?;
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err(Error::InvalidString(format!(
                    "forwarding secret file {} is empty",
                    resolved.display()
                )));
            }
            return Ok(trimmed.as_bytes().to_vec());
        } else if !inline_secret.is_empty() {
            write_secret_file(&resolved, inline_secret)?;
        }
    }
    Ok(inline_secret.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_proxy_properties_expands_to_full_velocity_config() {
        let dir = std::env::temp_dir().join(format!(
            "radproxy_expand_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("proxy.properties");
        fs::write(
            &path,
            "# RadByte configuration\nserver-ip=0.0.0.0\nserver-port=30000\nforwarding-mode=none\nbackend-addr=127.0.0.1:25567\n",
        )
        .unwrap();

        let cfg = ProxyConfig::load_or_create(&path).unwrap();
        assert_eq!(
            cfg.bind_addr,
            "0.0.0.0:30000".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(cfg.forwarding_mode, ForwardingMode::None);
        assert_eq!(
            cfg.backend_addr,
            Some("127.0.0.1:25567".parse::<SocketAddr>().unwrap())
        );

        let expanded = fs::read_to_string(&path).unwrap();
        assert!(expanded.contains("# Network and status"));
        assert!(expanded.contains("ping-passthrough="));
        assert!(expanded.contains("seamless-restart="));
        assert!(expanded.contains("# forced-host.play.example.com=lobby"));
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod hold_and_ping_tests {
    use super::*;

    #[test]
    fn hold_and_ping_defaults_and_deserialization_work() {
        let hold_default: HoldConfig = toml::from_str("").expect("empty [hold] should parse");
        assert!(hold_default.enabled);
        assert_eq!(hold_default.max_hold_seconds, 60);
        assert_eq!(hold_default.keepalive_interval_seconds, 5);
        assert!(hold_default.freeze_in_place);

        let ping_default: PingConfig = toml::from_str("").expect("empty [ping] should parse");
        assert_eq!(ping_default.mode, "proxy");
        assert_eq!(ping_default.max_players, 100);
        assert_eq!(ping_default.cache_seconds, 3);

        let custom_hold: HoldConfig = toml::from_str(
            r#"
            enabled = true
            max_hold_seconds = 300
            keepalive_interval_seconds = 5
            freeze_in_place = false
            status_actionbar = "Holding..."
            "#,
        )
        .expect("custom [hold] should parse");
        assert_eq!(custom_hold.max_hold_seconds, 300);
        assert_eq!(custom_hold.keepalive_interval_seconds, 5);
        assert!(!custom_hold.freeze_in_place);
        assert_eq!(custom_hold.status_actionbar, "Holding...");

        let custom_ping: PingConfig = toml::from_str(
            r#"
            mode = "passthrough"
            max_players = 50
            online_players_mode = "fake_plus_one"
            cache_seconds = 5
            "#,
        )
        .expect("custom [ping] should parse");
        assert_eq!(custom_ping.mode, "passthrough");
        assert_eq!(custom_ping.max_players, 50);
        assert_eq!(custom_ping.online_players_mode, "fake_plus_one");
        assert_eq!(custom_ping.cache_seconds, 5);
    }

    #[test]
    fn worker_threads_roundtrips_and_rejects_out_of_range() {
        let file: ProxyConfigFile = toml::from_str("worker_threads = 4").expect("parse");
        assert_eq!(file.worker_threads, Some(4));
        let toml_out = write_proxy_toml(&file);
        assert!(toml_out.contains("worker_threads = 4"), "{toml_out}");
        let reparsed: ProxyConfigFile = toml::from_str(&toml_out).expect("reparse");
        assert_eq!(reparsed.worker_threads, Some(4));

        let props = write_proxy_properties(&file).expect("props");
        assert!(props.contains("worker-threads=4"), "{props}");
        let back = read_proxy_properties(&props).expect("read props");
        assert_eq!(back.worker_threads, Some(4));

        // Out-of-range values are rejected when the config is loaded.
        let dir = std::env::temp_dir().join(format!("rad-worker-threads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("radproxy.toml");
        std::fs::write(&path, "worker_threads = 0\n").unwrap();
        assert!(ProxyConfig::load_or_create(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exact_proxy_toml_schema_parses_cleanly() {
        let toml_text = r#"
config_version = 1

[network]
server_ip = "51.195.148.135"
server_port = 30000
online_mode = false
prevent_client_proxy_connections = false
haproxy_protocol = false
haproxy_allow_untrusted = false
haproxy_trusted_proxies = []
tcp_fast_open = false

[forwarding]
forwarding_mode = "none"
forwarding_secret = "change-me-radbyte-secret"
proxy_brand = "RadProxy"
bungeecord_messaging = true

[status]
motd = "RadProxy"
motds = []
reloading_motd = "§e§lRadProxy §7| §6Server is restarting..."
favicon_path = "server-icon.png"
max_players = 90
enforce_max_players = false
ping_passthrough = "none"
sample_players_in_ping = false
hover_sample = []
online_players_mode = "actual"
fixed_online_players = 0
version_name = ""
override_version_display = false
cache_seconds = 3
announce_forge = false

[routing]
backend_addr = "10.0.0.1:40000"
default_server = "mayak"
try_servers = ["mayak"]
load_balance_strategy = "least_players"

[servers.mayak]
ip = "10.0.0.1"
port = 40000

[restart]
seamless_restart = true
seamless_restart_timeout_secs = 600
seamless_restart_poll_ms = 300
seamless_restart_keepalive_secs = 10
seamless_restart_freeze = true
seamless_restart_bossbar = true
seamless_restart_actionbar = "Server is restarting, holding your session..."
seamless_restart_message = "Server is restarting, please wait..."
transfer_on_restart = true
auto_return_from_fallback = true

[timeouts]
handshake_timeout_ms = 3000
connect_timeout_ms = 3000
read_timeout_ms = 30000
compression_threshold = -1
compression_level = -1
max_packet_size = 2097152
"#;
        let path = std::env::temp_dir().join("radproxy_exact_schema_test.toml");
        std::fs::write(&path, toml_text).unwrap();
        let cfg = ProxyConfig::load_or_create(&path).expect("exact proxy.toml schema must parse");
        let _ = std::fs::remove_file(&path);
        assert_eq!(cfg.bind_addr, "51.195.148.135:30000".parse().unwrap());
        assert!(cfg.seamless_restart);
        assert_eq!(cfg.max_packet_size, 2_097_152);
    }

    #[test]
    fn security_section_admins_are_loaded_and_lowercased() {
        let dir =
            std::env::temp_dir().join(format!("radproxy-security-admins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let toml_path = dir.join("proxy.toml");
        let toml_text = r#"
config_version = 2
[network]
server_ip = "0.0.0.0"
server_port = 30000
[forwarding]
forwarding_mode = "modern"
forwarding_secret = "test-secret-key-123456"
[servers.server]
ip = "127.0.0.1"
port = 25566
[restricted_servers]
creative = ["Builder"]
[security]
admins = ["AnarchByte", "lihtaryk"]
"#;
        fs::write(&toml_path, toml_text).unwrap();
        let cfg = ProxyConfig::load_or_create(&toml_path).expect("config must parse");
        assert!(cfg.admins.contains("anarchbyte"));
        assert!(cfg.admins.contains("lihtaryk"));

        // Round-trip through the generated TOML writer as well.
        let mut file = ProxyConfigFile {
            admins: vec!["AnarchByte".into(), "lihtaryk".into()],
            ..ProxyConfigFile::default()
        };
        file.restricted_servers
            .insert("creative".into(), vec!["Builder".into()]);
        fs::write(&toml_path, write_proxy_toml(&file)).unwrap();
        let cfg = ProxyConfig::load_or_create(&toml_path).expect("written config must parse");
        assert!(cfg.admins.contains("anarchbyte"));
        assert!(cfg.admins.contains("lihtaryk"));
        assert!(cfg.restricted_servers["creative"].contains("builder"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_mode_with_admins_on_public_bind_is_rejected_without_ack() {
        let dir = std::env::temp_dir().join(format!(
            "radproxy-offline-admin-risk-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let toml_path = dir.join("proxy.toml");

        let write = |server_ip: &str, ack: Option<bool>| {
            let ack_line =
                ack.map_or_else(String::new, |v| format!("allow_offline_admin_risk = {v}\n"));
            format!(
                "config_version = 2\n\
                 [network]\n\
                 server_ip = \"{server_ip}\"\n\
                 server_port = 30000\n\
                 online_mode = false\n\
                 {ack_line}\
                 [forwarding]\n\
                 forwarding_mode = \"none\"\n\
                 [servers.server]\n\
                 ip = \"127.0.0.1\"\n\
                 port = 25566\n\
                 [security]\n\
                 admins = [\"AnarchByte\"]\n"
            )
        };

        // Public bind + offline + admins + no acknowledgement: fail closed.
        fs::write(&toml_path, write("0.0.0.0", None)).unwrap();
        let err = ProxyConfig::load_or_create(&toml_path)
            .expect_err("offline+admins on a public bind must be rejected");
        assert!(
            format!("{err:?}").contains("allow_offline_admin_risk"),
            "rejection must name the acknowledgement flag: {err:?}"
        );

        // Explicit acknowledgement accepts the risky configuration.
        fs::write(&toml_path, write("0.0.0.0", Some(true))).unwrap();
        let cfg = ProxyConfig::load_or_create(&toml_path)
            .expect("acknowledged offline+admins config must load");
        assert!(!cfg.online_mode);
        assert!(cfg.admins.contains("anarchbyte"));

        // Loopback bind needs no acknowledgement.
        fs::write(&toml_path, write("127.0.0.1", None)).unwrap();
        let cfg = ProxyConfig::load_or_create(&toml_path)
            .expect("offline+admins on loopback must load without acknowledgement");
        // Unspecified backend_privileged_actions defaults to false (TOML
        // deserialization and the properties base default alike).
        assert!(!cfg.backend_privileged_actions);
        assert!(!ProxyConfigFile::default().backend_privileged_actions);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_disconnect_reasons_match_expected_and_ignore_kicks() {
        let reasons = default_restart_disconnect_reasons();
        let matches = |msg: &str| {
            let lower = msg.to_lowercase();
            reasons
                .iter()
                .any(|pat| !pat.is_empty() && lower.contains(&pat.to_lowercase()))
        };
        assert!(matches("Server closed"));
        assert!(matches("Server is restarting, please wait..."));
        assert!(matches("Сервер рестартится!"));
        assert!(!matches("You have been kicked by an operator"));
    }

    #[test]
    fn motd_color_translation_supports_ampersand_and_hex() {
        assert_eq!(
            translate_motd_colors("&b&lRadByte &#FF5500Network"),
            "§b§lRadByte §x§f§f§5§5§0§0Network"
        );
    }

    #[test]
    fn haproxy_allow_untrusted_on_non_loopback_bind_is_rejected() {
        let dir =
            std::env::temp_dir().join(format!("radproxy-haproxy-untrusted-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let toml_path = dir.join("proxy.toml");

        let write = |server_ip: &str| {
            format!(
                "config_version = 2\n\
                 [network]\n\
                 server_ip = \"{server_ip}\"\n\
                 server_port = 30000\n\
                 online_mode = true\n\
                 haproxy_protocol = true\n\
                 haproxy_allow_untrusted = true\n\
                 [forwarding]\n\
                 forwarding_mode = \"none\"\n\
                 [servers.server]\n\
                 ip = \"127.0.0.1\"\n\
                 port = 25566\n"
            )
        };

        // Any non-loopback bind (unspecified or a concrete public IP)
        // + untrusted PROXY headers: fail closed.
        for ip in ["0.0.0.0", "::", "192.0.2.1"] {
            fs::write(&toml_path, write(ip)).unwrap();
            let err = ProxyConfig::load_or_create(&toml_path)
                .expect_err("haproxy_allow_untrusted on non-loopback bind must be rejected");
            assert!(
                format!("{err:?}").contains("haproxy_allow_untrusted"),
                "rejection must name the flag: {err:?}"
            );
        }

        // Loopback bind (local reverse proxy only) still loads.
        fs::write(&toml_path, write("127.0.0.1")).unwrap();
        let cfg = ProxyConfig::load_or_create(&toml_path)
            .expect("haproxy_allow_untrusted on loopback must load");
        assert!(cfg.haproxy_allow_untrusted);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn canonical_ip_folds_ipv6_to_slash64_and_mapped_to_ipv4() {
        let a: IpAddr = "2001:db8:1234:5678:9abc:def0:1111:2222".parse().unwrap();
        let b: IpAddr = "2001:db8:1234:5678:ffff:eeee:3333:4444".parse().unwrap();
        let other64: IpAddr = "2001:db8:1234:5679:9abc:def0:1111:2222".parse().unwrap();
        assert_eq!(
            canonical_ip(a),
            canonical_ip(b),
            "same /64 must fold together"
        );
        assert_ne!(canonical_ip(a), canonical_ip(other64));

        let v4: IpAddr = "203.0.113.7".parse().unwrap();
        let mapped: IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        assert_eq!(canonical_ip(v4), v4, "IPv4 unchanged");
        assert_eq!(canonical_ip(mapped), v4, "IPv4-mapped folds to IPv4");
    }

    #[test]
    fn v1_proxy_toml_migrates_to_v2_unified_restart_with_backup() {
        let dir = std::env::temp_dir().join(format!("radproxy-v1-mig-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let toml_path = dir.join("proxy.toml");
        let v1_toml = r#"config_version = 1
[network]
bind_addr = "0.0.0.0:30000"
[servers]
server = "127.0.0.1:25566"
[restart]
seamless_restart = true
seamless_restart_timeout_secs = 120
seamless_restart_poll_ms = 250
seamless_restart_message = "Custom v1 restart"
"#;
        fs::write(&toml_path, v1_toml).unwrap();

        let cfg = ProxyConfig::load_or_create(&toml_path).unwrap();
        assert_eq!(cfg.config_version, 2);
        assert!(cfg.seamless_restart);
        assert_eq!(cfg.seamless_restart_timeout_secs, 120);
        assert_eq!(cfg.seamless_restart_poll_ms, 250);
        assert_eq!(cfg.seamless_restart_message, "Custom v1 restart");
        assert!(cfg.hold.hold_on_join);

        let bak = fs::read_to_string(dir.join("proxy.toml.bak")).unwrap();
        assert!(bak.contains("config_version = 1"));
        let migrated = fs::read_to_string(&toml_path).unwrap();
        assert!(migrated.contains("config_version = 2"));
        assert!(migrated.contains("enabled = true"));
        assert!(migrated.contains("hold_on_join = true"));
        assert!(!migrated.contains("[hold]"));

        let _ = fs::remove_dir_all(&dir);
    }
}
