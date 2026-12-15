//! Configuration (`rad.properties`) for `RadServer`.

use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Current RadServer configuration schema version.
pub const SERVER_CONFIG_VERSION: u32 = 3;

/// Hard maximum for `max_packet_size` (8 MiB), enforced at config load.
///
/// This equals `rad_core::codec::DEFAULT_MAX_UNCOMPRESSED_SIZE`: no single
/// (decompressed) Minecraft packet may exceed 8 MiB, and the vanilla
/// protocol's largest legitimate packets stay within the default 2 MiB.
/// Allowing an arbitrary configured value would let a peer grow receive
/// buffers up to that bound before a frame is rejected, so values above
/// this ceiling fail validation with a clear error instead of being clamped.
pub const HARD_MAX_PACKET_SIZE_BYTES: usize = rad_core::codec::DEFAULT_MAX_UNCOMPRESSED_SIZE;

/// Minimum effective `max_packet_size`; smaller configured values are raised
/// to this floor (preserving the historical `.max(4096)` behaviour).
pub const MIN_PACKET_SIZE_BYTES: usize = 4096;

/// Default process-global queued outbound byte budget (256 MiB).
/// See `crate::net::DEFAULT_GLOBAL_OUTBOUND_BYTES` for rationale.
pub const DEFAULT_MAX_GLOBAL_OUTBOUND_BYTES: usize = crate::net::DEFAULT_GLOBAL_OUTBOUND_BYTES;

/// Minimum accepted `max_global_outbound_bytes`.
pub const MIN_GLOBAL_OUTBOUND_BYTES: usize = 1024 * 1024;

/// Hard maximum for `max_global_outbound_bytes` (16 GiB).
///
/// The budget is a cap on actually-queued memory, not an allocation, but a
/// ceiling keeps a typo from silently disabling the bound entirely; 16 GiB
/// still covers the theoretical per-player maximum for ~256 players.
pub const HARD_MAX_GLOBAL_OUTBOUND_BYTES: usize = 16 * 1024 * 1024 * 1024;

/// Default cap on concurrent connections/logins (64).
///
/// Each accepted TCP connection holds one slot for the whole of its
/// connection task (login, status, configuration, and play — there is no
/// login-complete release hook), bounding slow-loris-style half-open login
/// tasks as well as total concurrent sessions.
pub const DEFAULT_MAX_CONCURRENT_LOGINS: usize = 64;

/// Hard maximum for `max_concurrent_logins`.
pub const HARD_MAX_CONCURRENT_LOGINS: usize = 1024;

/// Simulation behaviour profile (`simulation_profile`).
///
/// Per spec R-A3 every non-Vanilla behaviour is one catalogue rule with a
/// value per profile ([`SimulationRules`]):
/// - `balanced` (default, backwards compatible): optimised ticking,
///   security-sensitive exploits off, current RadByte fluid/fire subset.
/// - `vanilla`: tick-exact rules including exploits (e.g. headless pistons)
///   and the full fluid-interaction table; security caps stay on.
///
/// Precedence today: explicit config file value wins; omitted values fall
/// back to `balanced`. (No `env > file` override exists in this loader yet.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SimulationProfile {
    /// Optimised behaviour (default for existing configs).
    #[default]
    Balanced,
    /// Tick-exact Vanilla behaviour.
    Vanilla,
}

impl SimulationProfile {
    /// Stable lowercase config spelling (`"balanced"` / `"vanilla"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Vanilla => "vanilla",
        }
    }

    /// Parses `simulation_profile` (case-insensitive); the error names the
    /// accepted values so startup failures are self-explanatory.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "balanced" => Ok(Self::Balanced),
            "vanilla" => Ok(Self::Vanilla),
            other => Err(format!(
                "invalid simulation_profile '{other}'; expected \"balanced\" or \"vanilla\""
            )),
        }
    }
}

impl std::fmt::Display for SimulationProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SimulationProfile {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Typed rule catalogue derived from a [`SimulationProfile`] (spec R-A3).
///
/// Every field is a single deviation/tuning knob with one value per profile.
/// Fields marked *declared* are not yet consumed by the tick/sim loops
/// (their consumers live outside `config/` + `world/sim/`); fields marked
/// *consumed* are read by `WorldSim` today. Adding a rule here without a
/// consumer must keep the TODO so readers do not mistake it for live gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimulationRules {
    /// CONSUMED (`WorldSim::step_in_area`): balanced stops processing
    /// optional scheduled work once this many ms elapsed in the tick and
    /// defers the rest (`0` = no cap, vanilla).
    pub overload_tick_cap_ms: u32,
    /// CONSUMED (`world/sim` fluid scheduling): water spread delay in ticks.
    pub fluid_water_tick_delay_ticks: u64,
    /// CONSUMED: lava spread delay outside the Nether in ticks.
    pub fluid_lava_tick_delay_ticks: u64,
    /// CONSUMED: lava spread delay in the Nether in ticks.
    pub fluid_lava_nether_tick_delay_ticks: u64,
    /// CONSUMED (`step_fluid_spread`): infinite-water source formation.
    pub infinite_water_enabled: bool,
    /// CONSUMED: full lava/water interaction table (falling-lava stone,
    /// soul-soil/blue-ice basalt, downward lava-into-water) vs the balanced
    /// subset (water-into-lava and horizontal obsidian/cobblestone only).
    pub fluid_interactions_full: bool,
    /// CONSUMED (`update_piston_at_in`): maximum pushed blocks (== 12,
    /// `mechanics::PISTON_PUSH_LIMIT`).
    pub piston_push_limit: usize,
    /// CONSUMED: headless-piston retraction pull. Balanced requires the
    /// piston head to be present to pull (security fix); vanilla keeps the
    /// classic headless behaviour.
    pub headless_piston_exploit: bool,
    /// CONSUMED (`SimAction::FireExtinguish` handler): fire aging/spread/
    /// burnout basics vs balanced extinguish-when-unsupported only.
    pub fire_spread_enabled: bool,
    /// DECLARED (TODO): parallel per-dimension ticking. The net tick loop
    /// still ticks dimensions sequentially behind the single
    /// `RwLock<WorldState>`; flipping this alone does not parallelise.
    pub parallel_dimension_tick: bool,
    /// DECLARED (TODO): mob activation range in blocks (`0` = no extra
    /// gating). Consumer is the entity tick outside `world/sim/`.
    pub activation_range_blocks: u32,
    /// DECLARED (TODO): per-tick mob-tick budget for the entity tick.
    pub mob_tick_budget_per_tick: u32,
    /// DECLARED (TODO): natural-spawn interval scaling, permille
    /// (`1000` = unscaled). Consumer is the spawn logic in `gameplay/`.
    pub spawn_interval_scale_permille: u32,
}

impl Default for SimulationRules {
    fn default() -> Self {
        Self::for_profile(SimulationProfile::Balanced)
    }
}

impl SimulationRules {
    /// Rule values for `profile`.
    #[must_use]
    pub const fn for_profile(profile: SimulationProfile) -> Self {
        match profile {
            SimulationProfile::Balanced => Self {
                overload_tick_cap_ms: 35,
                fluid_water_tick_delay_ticks: 5,
                fluid_lava_tick_delay_ticks: 30,
                fluid_lava_nether_tick_delay_ticks: 10,
                infinite_water_enabled: true,
                fluid_interactions_full: false,
                piston_push_limit: 12,
                headless_piston_exploit: false,
                fire_spread_enabled: false,
                parallel_dimension_tick: true,
                activation_range_blocks: 32,
                mob_tick_budget_per_tick: 256,
                spawn_interval_scale_permille: 1000,
            },
            SimulationProfile::Vanilla => Self {
                overload_tick_cap_ms: 0,
                fluid_water_tick_delay_ticks: 5,
                fluid_lava_tick_delay_ticks: 30,
                fluid_lava_nether_tick_delay_ticks: 10,
                infinite_water_enabled: true,
                fluid_interactions_full: true,
                piston_push_limit: 12,
                headless_piston_exploit: true,
                fire_spread_enabled: true,
                parallel_dimension_tick: false,
                activation_range_blocks: 0,
                mob_tick_budget_per_tick: u32::MAX,
                spawn_interval_scale_permille: 1000,
            },
        }
    }
}

/// Forwarding mode expected from the upstream proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ServerForwardingMode {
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

/// Serializable RadServer configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfigFile {
    /// Configuration schema version (currently `1`).
    #[serde(default = "default_config_version")]
    pub config_version: u32,
    /// Address and port to listen on (e.g., `"127.0.0.1:25565"`).
    pub bind_addr: String,
    /// Optional IP address override (paired with `server_port` in `server.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_ip: Option<String>,
    /// Optional port override (paired with `server_ip` in `server.toml`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_port: Option<u16>,
    /// Enable TCP Fast Open on Linux listeners.
    #[serde(default)]
    pub tcp_fast_open: bool,
    /// Expected proxy forwarding mode (`"modern"`, `"legacy"`, `"bungeeguard"`, or `"none"`).
    pub forwarding_mode: ServerForwardingMode,
    /// Shared secret for `modern` (Velocity) or `bungeeguard` forwarding.
    pub forwarding_secret: String,
    /// Server list MOTD.
    pub motd: String,
    /// Optional path to a 64x64 PNG server icon (`server-icon.png`).
    #[serde(default = "default_favicon_path")]
    pub favicon_path: String,
    /// Maximum players reported.
    pub max_players: i32,
    /// View distance in chunks (`2..=16`).
    pub view_distance: i32,
    /// Simulation distance in chunks (`2..=32`). When omitted in an existing config, inherits `view_distance`.
    #[serde(default)]
    pub simulation_distance: Option<i32>,
    /// Target ticks per second (default `20`).
    pub tps: u32,
    /// Default game mode (properties use survival, creative, adventure or spectator).
    #[serde(
        default = "default_game_mode",
        deserialize_with = "deserialize_game_mode"
    )]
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
    pub lobby_server: Option<String>,
    /// Maximum allowed uncompressed packet size in bytes
    /// (`4096..=8388608`; values above the 8 MiB hard ceiling are rejected).
    pub max_packet_size: usize,
    /// Packet compression threshold in bytes (vanilla
    /// `network-compression-threshold`; `-1` disables compression,
    /// `>= 0` sends `SetCompression` during login and compresses
    /// packets whose uncompressed size reaches the threshold, default `256`).
    #[serde(default = "default_compression_threshold")]
    pub compression_threshold: i32,
    /// Process-global queued outbound byte budget across all players
    /// (`1048576..=17179869184`, and at least `max_packet_size`).
    #[serde(default = "default_max_global_outbound_bytes")]
    pub max_global_outbound_bytes: usize,
    /// Maximum concurrent connections/logins (`1..=1024`); a slot is held
    /// for the whole connection task. Connections beyond the cap are
    /// rejected immediately.
    #[serde(default = "default_max_concurrent_logins")]
    pub max_concurrent_logins: usize,
    /// Timeout for each login packet, in seconds.
    pub login_timeout_secs: u64,
    /// Timeout for the proxy forwarding response, in seconds.
    pub forwarding_timeout_secs: u64,
    /// Allow direct LAN/loopback clients when Velocity modern forwarding is declined.
    pub allow_direct_lan: bool,
    /// Deadline for client configuration, in seconds.
    pub configuration_timeout_secs: u64,
    /// Timeout while waiting for a play packet, in seconds.
    pub play_read_timeout_secs: u64,
    /// Usernames (case-insensitive) allowed to run admin commands (`/summon`, `/heal`, `/save`).
    #[serde(default)]
    pub admins: Vec<String>,
    /// Maximum number of active mobs in the world.
    #[serde(default = "default_max_mobs")]
    pub max_mobs: usize,
    /// Periodic autosave interval in seconds (`0` disables autosave).
    #[serde(default = "default_autosave_interval_secs")]
    pub autosave_interval_secs: u64,
    /// World generator type (`"flat"` or `"seeded"`).
    #[serde(default = "default_world_type")]
    pub world_type: String,
    /// World generation seed used when `world_type = "seeded"`.
    #[serde(default)]
    pub world_seed: i64,
    /// World directory / level name (vanilla `level-name`, default `"world"`).
    #[serde(default = "default_level_name")]
    pub level_name: String,
    /// Game difficulty (`"peaceful"`/`0`, `"easy"`/`1`, `"normal"`/`2`, `"hard"`/`3`; default `1` = easy).
    #[serde(
        default = "default_difficulty",
        deserialize_with = "deserialize_difficulty"
    )]
    pub difficulty: u8,
    /// Whether player-versus-player combat is enabled (default `true`).
    #[serde(default = "default_true")]
    pub pvp: bool,
    /// Simulation behaviour profile (`"balanced"` default, or `"vanilla"`).
    /// See [`SimulationProfile`] / [`SimulationRules`]; omitted in legacy
    /// configs and deserialises to `balanced`.
    #[serde(default)]
    pub simulation_profile: SimulationProfile,
    /// Force players into the server default `game_mode` on every join (`force-gamemode`, default `false`).
    #[serde(default)]
    pub force_gamemode: bool,
    /// Optional startup whitelist toggle (`white-list`). When omitted, preserves `world/access_control.json`.
    #[serde(default)]
    pub white_list: Option<bool>,
    /// Kick online non-whitelisted non-op players when whitelist is enabled or reloaded (`enforce-whitelist`).
    #[serde(default)]
    pub enforce_whitelist: bool,
    /// Optional HTTP bind address for Prometheus `/metrics` (e.g., `"127.0.0.1:9102"`).
    #[serde(default)]
    pub metrics_bind_addr: Option<String>,
    /// Optional bearer token required as `Authorization: Bearer <token>`
    /// on the `/metrics` endpoint. When unset, `/metrics` is
    /// unauthenticated (only safe on loopback). Never auto-generated:
    /// the operator sets it explicitly.
    #[serde(default)]
    pub metrics_token: Option<String>,
    /// Default operator permission level (`1..=4`, vanilla `op-permission-level`, default `4`).
    #[serde(default = "default_op_permission_level")]
    pub op_permission_level: u8,
    /// Radius in blocks around spawn protected from non-op block edits (`0` disables, default `16`).
    #[serde(default = "default_spawn_protection")]
    pub spawn_protection: i32,
    /// Respond to Server List Ping status requests (`enable-status`, default `true`).
    #[serde(default = "default_true")]
    pub enable_status: bool,
    /// Hide online player count/sample in Server List Ping (`hide-online-players`, default `false`).
    #[serde(default)]
    pub hide_online_players: bool,
    /// Enable Hardcore mode (`hardcore`, default `false`; forces difficulty to Hard and switches dead players to Spectator).
    #[serde(default)]
    pub hardcore: bool,
    /// Kick players after this many idle minutes (`player-idle-timeout`, `0` disables, max `1440`).
    #[serde(default)]
    pub player_idle_timeout: i32,
    /// Maximum X/Z world radius in blocks (`max-world-size`, `1..=29999984`, default `29999984`).
    #[serde(default = "default_max_world_size")]
    pub max_world_size: i32,
    /// Allow loading **native** `.radon` payloads (in-process shared
    /// libraries). Default `false`: native payloads are skipped even when
    /// correctly signed. When `true`, a native payload still requires a
    /// v2 package whose Ed25519 signature verifies against
    /// `trusted_radon_keys`.
    #[serde(default)]
    pub allow_native_radons: bool,
    /// Trusted Ed25519 signers for signed `.radon` packages, as a flat
    /// list of `"key-id:hex-public-key"` strings (64 hex chars). Shown in
    /// `server.toml` under `[radon]` and in properties as a comma-joined
    /// list. Invalid entries fail config validation at load.
    #[serde(default)]
    pub trusted_radon_keys: Vec<String>,
}

fn default_config_version() -> u32 {
    SERVER_CONFIG_VERSION
}

fn default_max_mobs() -> usize {
    70
}

fn default_autosave_interval_secs() -> u64 {
    300
}

fn default_world_type() -> String {
    "seeded".into()
}

fn default_level_name() -> String {
    "world".into()
}

fn default_difficulty() -> u8 {
    2
}

fn default_true() -> bool {
    true
}

fn default_op_permission_level() -> u8 {
    4
}

fn default_spawn_protection() -> i32 {
    16
}

fn default_max_world_size() -> i32 {
    29_999_984
}

fn default_compression_threshold() -> i32 {
    256
}

fn default_max_global_outbound_bytes() -> usize {
    DEFAULT_MAX_GLOBAL_OUTBOUND_BYTES
}

fn default_max_concurrent_logins() -> usize {
    DEFAULT_MAX_CONCURRENT_LOGINS
}

fn default_favicon_path() -> String {
    "server-icon.png".into()
}

fn default_game_mode() -> u8 {
    0
}

fn deserialize_game_mode<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct GameModeVisitor;
    impl serde::de::Visitor<'_> for GameModeVisitor {
        type Value = u8;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("game_mode 0..=3 or \"survival\"|\"creative\"|\"adventure\"|\"spectator\"")
        }

        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<u8, E> {
            u8::try_from(v)
                .ok()
                .filter(|&m| m <= 3)
                .ok_or_else(|| E::custom(format!("invalid game_mode {v}; expected 0..=3")))
        }

        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<u8, E> {
            u8::try_from(v)
                .ok()
                .filter(|&m| m <= 3)
                .ok_or_else(|| E::custom(format!("invalid game_mode {v}; expected 0..=3")))
        }

        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<u8, E> {
            match v.trim().to_ascii_lowercase().as_str() {
                "survival" | "0" => Ok(0),
                "creative" | "1" => Ok(1),
                "adventure" | "2" => Ok(2),
                "spectator" | "3" => Ok(3),
                _ => Err(E::custom(format!(
                    "invalid game_mode '{v}'; expected survival/creative/adventure/spectator or 0..=3"
                ))),
            }
        }
    }
    deserializer.deserialize_any(GameModeVisitor)
}

fn deserialize_difficulty<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct DiffVisitor;
    impl serde::de::Visitor<'_> for DiffVisitor {
        type Value = u8;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("difficulty 0..=3 or \"peaceful\"|\"easy\"|\"normal\"|\"hard\"")
        }

        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<u8, E> {
            u8::try_from(v)
                .ok()
                .filter(|&d| d <= 3)
                .ok_or_else(|| E::custom(format!("invalid difficulty {v}; expected 0..=3")))
        }

        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<u8, E> {
            u8::try_from(v)
                .ok()
                .filter(|&d| d <= 3)
                .ok_or_else(|| E::custom(format!("invalid difficulty {v}; expected 0..=3")))
        }

        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<u8, E> {
            match v.trim().to_ascii_lowercase().as_str() {
                "0" | "peaceful" => Ok(0),
                "1" | "easy" => Ok(1),
                "2" | "normal" => Ok(2),
                "3" | "hard" => Ok(3),
                other => Err(E::custom(format!(
                    "invalid difficulty '{other}'; expected peaceful, easy, normal, or hard"
                ))),
            }
        }
    }
    deserializer.deserialize_any(DiffVisitor)
}

impl Default for ServerConfigFile {
    fn default() -> Self {
        Self {
            config_version: SERVER_CONFIG_VERSION,
            bind_addr: "127.0.0.1:25565".into(),
            server_ip: None,
            server_port: None,
            tcp_fast_open: false,
            forwarding_mode: ServerForwardingMode::None,
            forwarding_secret: "change-me-radbyte-secret".into(),
            motd: "RadServer".into(),
            favicon_path: default_favicon_path(),
            max_players: 20,
            view_distance: 12,
            simulation_distance: Some(8),
            tps: 20,
            game_mode: 0,
            spawn_x: 0.5,
            spawn_y: 64.0,
            spawn_z: 0.5,
            brand: "RadServer".into(),
            lobby_server: Some("limbo".into()),
            max_packet_size: 2 * 1024 * 1024,
            compression_threshold: default_compression_threshold(),
            max_global_outbound_bytes: default_max_global_outbound_bytes(),
            max_concurrent_logins: default_max_concurrent_logins(),
            login_timeout_secs: 10,
            forwarding_timeout_secs: 5,
            allow_direct_lan: false,
            configuration_timeout_secs: 10,
            play_read_timeout_secs: 35,
            admins: Vec::new(),
            max_mobs: 256,
            autosave_interval_secs: 300,
            world_type: default_world_type(),
            world_seed: 0,
            level_name: default_level_name(),
            difficulty: default_difficulty(),
            pvp: true,
            simulation_profile: SimulationProfile::Balanced,
            force_gamemode: false,
            white_list: Some(false),
            enforce_whitelist: false,
            metrics_bind_addr: None,
            metrics_token: None,
            op_permission_level: default_op_permission_level(),
            spawn_protection: default_spawn_protection(),
            enable_status: true,
            hide_online_players: false,
            hardcore: false,
            player_idle_timeout: 0,
            max_world_size: default_max_world_size(),
            allow_native_radons: false,
            trusted_radon_keys: Vec::new(),
        }
    }
}

/// Validated runtime configuration for `RadServer`.
fn format_game_mode_name(mode: u8) -> &'static str {
    match mode {
        1 => "creative",
        2 => "adventure",
        3 => "spectator",
        _ => "survival",
    }
}

fn format_difficulty_name(diff: u8) -> &'static str {
    match diff {
        0 => "peaceful",
        1 => "easy",
        3 => "hard",
        _ => "normal",
    }
}

/// Runtime server configuration.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Parsed socket address to bind.
    pub bind_addr: SocketAddr,
    /// Enable TCP Fast Open on Linux listeners.
    pub tcp_fast_open: bool,
    /// Expected forwarding mode.
    pub forwarding_mode: ServerForwardingMode,
    /// Shared secret bytes.
    pub forwarding_secret: Vec<u8>,
    /// Server list MOTD.
    pub motd: String,
    /// Pre-encoded `data:image/png;base64,...` favicon if present.
    pub favicon: Option<String>,
    /// Maximum players reported.
    pub max_players: i32,
    /// View distance in chunks (`2..=16`).
    pub view_distance: i32,
    /// Simulation distance in chunks (`2..=32`).
    pub simulation_distance: i32,
    /// Target ticks per second.
    pub tps: u32,
    /// Default player game mode (`0..=3`).
    pub game_mode: u8,
    /// Spawn X coordinate.
    pub spawn_x: f64,
    /// Spawn Y coordinate.
    pub spawn_y: f64,
    /// Spawn Z coordinate.
    pub spawn_z: f64,
    /// `minecraft:brand` string.
    pub brand: String,
    /// Optional `bungeecord:main` target for `/lobby` / `/hub`.
    pub lobby_server: Option<String>,
    /// Maximum uncompressed packet size (`4096..=8388608`).
    pub max_packet_size: usize,
    /// Packet compression threshold (`-1` disables; `>= 0` is server-wide
    /// for every login leg — see `ServerConfig::compression_config`).
    pub compression_threshold: i32,
    /// Process-global queued outbound byte budget across all players.
    pub max_global_outbound_bytes: usize,
    /// Maximum concurrent connections/logins (slot held for the whole task).
    pub max_concurrent_logins: usize,
    /// Login packet timeout in seconds.
    pub login_timeout_secs: u64,
    /// Proxy forwarding timeout in seconds.
    pub forwarding_timeout_secs: u64,
    /// Allow direct LAN/loopback clients when Velocity modern forwarding is declined.
    pub allow_direct_lan: bool,
    /// Configuration deadline in seconds.
    pub configuration_timeout_secs: u64,
    /// Play packet read timeout in seconds.
    pub play_read_timeout_secs: u64,
    /// Admin usernames (lowercase).
    pub admins: std::collections::HashSet<String>,
    /// Maximum active mobs allowed in the world.
    pub max_mobs: usize,
    /// Periodic autosave interval in seconds (`0` disables autosave).
    pub autosave_interval_secs: u64,
    /// World generator type (`"flat"` or `"seeded"`).
    pub world_type: String,
    /// World generation seed.
    pub world_seed: i64,
    /// World directory / level name (`level-name`).
    pub level_name: String,
    /// Game difficulty (`0`=peaceful, `1`=easy, `2`=normal, `3`=hard).
    pub difficulty: u8,
    /// Whether PvP combat is enabled.
    pub pvp: bool,
    /// Simulation behaviour profile (see [`SimulationRules::for_profile`]).
    pub simulation_profile: SimulationProfile,
    /// Force default `game_mode` on join.
    pub force_gamemode: bool,
    /// Optional startup whitelist override (`white-list`).
    pub white_list: Option<bool>,
    /// Kick online non-whitelisted non-ops when whitelist is enabled or reloaded.
    pub enforce_whitelist: bool,
    /// Optional HTTP bind address for Prometheus `/metrics`.
    pub metrics_bind_addr: Option<SocketAddr>,
    /// Optional bearer token required on `/metrics` (`Authorization: Bearer <token>`).
    pub metrics_token: Option<String>,
    /// Default operator permission level (`1..=4`).
    pub op_permission_level: u8,
    /// Spawn protection radius in blocks (`0` disables).
    pub spawn_protection: i32,
    /// Whether Server List Ping status responses are enabled.
    pub enable_status: bool,
    /// Whether online player count is hidden in Server List Ping.
    pub hide_online_players: bool,
    /// Whether Hardcore mode is enabled (forces difficulty=3 and Spectator on death).
    pub hardcore: bool,
    /// Idle kick timeout in minutes (`0` disables, clamped to `0..=1440`).
    pub player_idle_timeout: i32,
    /// Maximum X/Z world radius in blocks (`1..=29999984`).
    pub max_world_size: i32,
    /// Allow loading signed native `.radon` payloads (default `false`).
    pub allow_native_radons: bool,
    /// Trusted Ed25519 radon signers as `(key_id, public_key)` pairs,
    /// parsed from `trusted_radon_keys` (`"id:hex"` entries).
    pub trusted_radon_keys: Vec<(String, [u8; 32])>,
}

/// Parses one `trusted_radon_keys` entry of the form
/// `"key-id:64-char-hex-ed25519-public-key"`. The split is at the *last*
/// `:` (signer ids may themselves contain `:`); the id is validated by
/// `radon_abi` and the key must be exactly 64 hex chars (32 bytes).
pub fn parse_trusted_radon_key(entry: &str) -> Result<(String, [u8; 32]), String> {
    let entry = entry.trim();
    let (id, hex) = entry.rsplit_once(':').ok_or_else(|| {
        format!("invalid trusted_radon_keys entry '{entry}': expected \"key-id:<64 hex chars>\"")
    })?;
    radon_abi::package::validate_signer_key_id(id)
        .map_err(|e| format!("invalid trusted_radon_keys entry '{entry}': {e}"))?;
    if hex.len() != 64 {
        return Err(format!(
            "invalid trusted_radon_keys entry '{entry}': public key must be 64 hex chars, got {}",
            hex.len()
        ));
    }
    let mut key = [0u8; 32];
    for (i, pair) in hex.as_bytes().chunks(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16).ok_or_else(|| {
            format!("invalid trusted_radon_keys entry '{entry}': non-hex character in public key")
        })?;
        let lo = (pair[1] as char).to_digit(16).ok_or_else(|| {
            format!("invalid trusted_radon_keys entry '{entry}': non-hex character in public key")
        })?;
        key[i] = ((hi << 4) | lo) as u8;
    }
    Ok((id.to_owned(), key))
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

/// True when direct logins are unverified (`forwarding_mode = none`) yet
/// reachable from non-local peers, so any username can be impersonated.
fn should_warn_direct_login(bind_addr: SocketAddr, mode: ServerForwardingMode) -> bool {
    mode == ServerForwardingMode::None && !is_loopback_bind(bind_addr)
}

impl ServerConfig {
    /// Rule catalogue derived from `simulation_profile` (spec R-A3).
    #[must_use]
    pub fn simulation_rules(&self) -> SimulationRules {
        SimulationRules::for_profile(self.simulation_profile)
    }

    /// Compression state for every login leg of this server, or `None`
    /// when `compression_threshold < 0` (disabled). The threshold is a
    /// single server-wide value (never negotiated per session), which is
    /// what makes shared broadcast bytes reframed by each connection's
    /// writer task valid for every recipient (plan 8.9).
    #[must_use]
    pub fn compression_config(&self) -> Option<rad_core::codec::CompressionConfig> {
        (self.compression_threshold >= 0)
            .then(|| rad_core::codec::CompressionConfig::new(self.compression_threshold as usize))
    }

    /// Builds validated runtime config from a [`ServerConfigFile`].
    pub fn from_file_struct(file: ServerConfigFile) -> Result<Self, String> {
        if matches!(
            file.forwarding_mode,
            ServerForwardingMode::Modern | ServerForwardingMode::BungeeGuard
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
                "forwarding_mode=none on a non-loopback bind: anyone who can reach this port can log in directly with any username (the offline UUID is derived from the name), impersonating any player including admins. Keep RadServer behind RadProxy/a private network or set a forwarding mode; backend ports must never be public."
            );
        }
        let level_name = file.level_name.trim().to_owned();
        if level_name.is_empty()
            || level_name == "."
            || level_name == ".."
            || level_name.contains("..")
            || level_name.contains('/')
            || level_name.contains('\\')
            || level_name.contains(':')
            || level_name.contains('\0')
        {
            return Err(format!(
                "invalid level_name '{}': must be a simple relative directory name",
                file.level_name
            ));
        }
        if !(1..=4).contains(&file.op_permission_level) {
            return Err(format!(
                "invalid op_permission_level {}: expected 1..=4",
                file.op_permission_level
            ));
        }
        if file.spawn_protection < 0 {
            return Err(format!(
                "invalid spawn_protection {}: expected >= 0",
                file.spawn_protection
            ));
        }
        if file.difficulty > 3 {
            return Err(format!(
                "invalid difficulty {}: expected 0..=3",
                file.difficulty
            ));
        }
        for (name, value) in [
            ("login-timeout-secs", file.login_timeout_secs),
            ("forwarding-timeout-secs", file.forwarding_timeout_secs),
            (
                "configuration-timeout-secs",
                file.configuration_timeout_secs,
            ),
            ("play-read-timeout-secs", file.play_read_timeout_secs),
        ] {
            if !(1..=300).contains(&value) {
                return Err(format!("invalid {name}: expected 1..=300 seconds"));
            }
        }
        if file.max_packet_size > HARD_MAX_PACKET_SIZE_BYTES {
            return Err(format!(
                "invalid max_packet_size {}: hard maximum is {} bytes (8 MiB); \
                 larger packets are not accepted by the Minecraft protocol/codec bounds",
                file.max_packet_size, HARD_MAX_PACKET_SIZE_BYTES
            ));
        }
        if file.compression_threshold < -1 {
            return Err(format!(
                "invalid compression_threshold {}: expected -1 (disabled) or >= 0",
                file.compression_threshold
            ));
        }
        let max_packet_size = file.max_packet_size.max(MIN_PACKET_SIZE_BYTES);
        if !matches!(
            file.max_global_outbound_bytes,
            MIN_GLOBAL_OUTBOUND_BYTES..=HARD_MAX_GLOBAL_OUTBOUND_BYTES
        ) {
            return Err(format!(
                "invalid max_global_outbound_bytes {}: expected {}..={} bytes",
                file.max_global_outbound_bytes,
                MIN_GLOBAL_OUTBOUND_BYTES,
                HARD_MAX_GLOBAL_OUTBOUND_BYTES
            ));
        }
        if file.max_global_outbound_bytes < max_packet_size {
            return Err(format!(
                "invalid max_global_outbound_bytes {}: must be at least max_packet_size ({}) \
                 so that a single maximum-size packet can be queued",
                file.max_global_outbound_bytes, max_packet_size
            ));
        }
        if !(1..=HARD_MAX_CONCURRENT_LOGINS).contains(&file.max_concurrent_logins) {
            return Err(format!(
                "invalid max_concurrent_logins {}: expected 1..={}",
                file.max_concurrent_logins, HARD_MAX_CONCURRENT_LOGINS
            ));
        }
        let view_distance = file.view_distance.clamp(2, 32);
        let simulation_distance = match file.simulation_distance {
            Some(val) => {
                if !(2..=32).contains(&val) {
                    return Err(format!(
                        "invalid simulation_distance {val}: expected 2..=32"
                    ));
                }
                val
            }
            None => view_distance,
        };
        if file.player_idle_timeout < 0 {
            return Err(format!(
                "invalid player_idle_timeout {}: expected >= 0",
                file.player_idle_timeout
            ));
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
        let mut trusted_radon_keys: Vec<(String, [u8; 32])> = Vec::new();
        for entry in &file.trusted_radon_keys {
            let parsed = parse_trusted_radon_key(entry)?;
            if trusted_radon_keys.iter().any(|(id, _)| *id == parsed.0) {
                return Err(format!(
                    "invalid trusted_radon_keys entry '{entry}': duplicate signer key id '{}'",
                    parsed.0
                ));
            }
            trusted_radon_keys.push(parsed);
        }
        let difficulty = if file.hardcore { 3 } else { file.difficulty };
        Ok(Self {
            bind_addr,
            tcp_fast_open: file.tcp_fast_open,
            forwarding_mode: file.forwarding_mode,
            forwarding_secret: file.forwarding_secret.into_bytes(),
            motd: file.motd,
            favicon: rad_core::load_favicon_data_uri(&file.favicon_path),
            max_players: file.max_players.max(1),
            view_distance,
            simulation_distance,
            tps: file.tps.clamp(1, 100),
            game_mode: file.game_mode.min(3),
            spawn_x: file.spawn_x,
            spawn_y: file.spawn_y,
            spawn_z: file.spawn_z,
            brand: file.brand,
            lobby_server: file.lobby_server,
            max_packet_size,
            compression_threshold: file.compression_threshold,
            max_global_outbound_bytes: file.max_global_outbound_bytes,
            max_concurrent_logins: file.max_concurrent_logins,
            login_timeout_secs: file.login_timeout_secs,
            forwarding_timeout_secs: file.forwarding_timeout_secs,
            allow_direct_lan: file.allow_direct_lan,
            configuration_timeout_secs: file.configuration_timeout_secs,
            play_read_timeout_secs: file.play_read_timeout_secs,
            admins: file
                .admins
                .into_iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
            max_mobs: file.max_mobs.clamp(1, 4096),
            autosave_interval_secs: file.autosave_interval_secs,
            world_type: file.world_type,
            world_seed: file.world_seed,
            level_name,
            difficulty,
            pvp: file.pvp,
            simulation_profile: file.simulation_profile,
            force_gamemode: file.force_gamemode,
            white_list: file.white_list,
            enforce_whitelist: file.enforce_whitelist,
            metrics_bind_addr,
            metrics_token,
            op_permission_level: file.op_permission_level,
            spawn_protection: file.spawn_protection,
            enable_status: file.enable_status,
            hide_online_players: file.hide_online_players,
            hardcore: file.hardcore,
            player_idle_timeout: file.player_idle_timeout.clamp(0, 1440),
            max_world_size: file.max_world_size.clamp(1, 29_999_984),
            allow_native_radons: file.allow_native_radons,
            trusted_radon_keys,
        })
    }

    /// Loads properties, migrating a sibling legacy TOML file when necessary.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        if path.extension().is_some_and(|ext| ext == "toml") {
            let file = if path.exists() {
                let raw = std::fs::read_to_string(path)
                    .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
                if raw
                    .trim_start_matches('\u{feff}')
                    .starts_with("# RadByte configuration")
                {
                    let migrated = read_properties(&raw)
                        .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
                    std::fs::write(path, write_server_toml(&migrated))
                        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
                    migrated
                } else {
                    let mut parsed = parse_server_toml(&raw)
                        .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
                    if migrate_legacy_server_config(&mut parsed) {
                        std::fs::write(path, write_server_toml(&parsed))
                            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
                    }
                    parsed
                }
            } else {
                let legacy = path.with_file_name("radserver.toml");
                let file = if legacy.exists() {
                    let raw = std::fs::read_to_string(&legacy)
                        .map_err(|e| format!("failed to read {}: {e}", legacy.display()))?;
                    parse_server_toml(&raw)
                        .map_err(|e| format!("failed to parse {}: {e}", legacy.display()))?
                } else {
                    ServerConfigFile::default()
                };
                std::fs::write(path, write_server_toml(&file))
                    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
                file
            };
            return Self::from_file_struct(file);
        }
        if !path.exists() {
            let legacy = path.with_file_name("radserver.toml");
            let file = if legacy.exists() {
                let raw = std::fs::read_to_string(&legacy)
                    .map_err(|e| format!("failed to read {}: {e}", legacy.display()))?;
                toml::from_str::<ServerConfigFile>(&raw)
                    .map_err(|e| format!("failed to parse {}: {e}", legacy.display()))?
            } else {
                ServerConfigFile::default()
            };
            let contents = write_properties(&file)?;
            let extra = write_extra_properties(&file)?;
            let extra_path = extra_config_path(path)?;
            // An existing extra file takes effect even when the main file is new.
            let effective_extra = if extra_path.exists() {
                std::fs::read_to_string(&extra_path)
                    .map_err(|e| format!("failed to read {}: {e}", extra_path.display()))?
            } else {
                extra.clone()
            };
            let validated = Self::from_file_struct(read_properties(&format!(
                "{contents}\n{effective_extra}"
            ))?)?;
            if !extra_path.exists() {
                if let Some(parent) = extra_path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
                }
                std::fs::write(&extra_path, extra)
                    .map_err(|e| format!("failed to create {}: {e}", extra_path.display()))?;
            }
            use std::io::Write;
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .map_err(|e| format!("failed to create {}: {e}", path.display()))?;
            output
                .write_all(contents.as_bytes())
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            return Ok(validated);
        }
        let mut raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let extra_path = extra_config_path(path)?;
        if extra_path.exists() {
            raw.push('\n');
            raw.push_str(
                &std::fs::read_to_string(&extra_path)
                    .map_err(|e| format!("failed to read {}: {e}", extra_path.display()))?,
            );
        }
        Self::from_file_struct(
            read_properties(&raw)
                .map_err(|e| format!("failed to parse {}: {e}", path.display()))?,
        )
    }
}

fn parse_server_toml(raw: &str) -> Result<ServerConfigFile, String> {
    let mut table: toml::Table = toml::from_str(raw).map_err(|e| e.to_string())?;
    for section in [
        "network",
        "status",
        "world",
        "world_extra",
        "gameplay",
        "spawn",
        "players",
        "security",
        "forwarding",
        "proxy_links",
        "metrics",
        "timeouts",
        "radon",
    ] {
        if let Some(toml::Value::Table(sub)) = table.remove(section) {
            for (k, v) in sub {
                table.insert(k, v);
            }
        }
    }
    toml::Value::Table(table)
        .try_into::<ServerConfigFile>()
        .map_err(|e| e.to_string())
}

fn write_server_toml(file: &ServerConfigFile) -> String {
    let base_addr: SocketAddr = file
        .bind_addr
        .parse()
        .unwrap_or_else(|_| "127.0.0.1:25565".parse().unwrap());
    let server_ip = file
        .server_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| base_addr.ip().to_string());
    let server_port = file.server_port.unwrap_or_else(|| base_addr.port());
    let forwarding = match file.forwarding_mode {
        ServerForwardingMode::None => "none",
        ServerForwardingMode::Legacy => "legacy",
        ServerForwardingMode::BungeeGuard => "bungeeguard",
        ServerForwardingMode::Modern => "modern",
    };
    let mut out = format!(
        r#"# ==============================================================================
#  ____      _    ____  ____  _____ ______     _______ ____
# |  _ \    / \  |  _ \/ ___|| ____|  _ \ \   / / ____|  _ \
# | |_) |  / _ \ | | | \___ \|  _| | |_) \ \ / /|  _| | |_) |
# |  _ <  / ___ \| |_| |___) | |___|  _ < \ V / | |___|  _ <
# |_| \_\/_/   \_\____/|____/|_____|_| \_\ \_/  |_____|_| \_\
#
# server.toml — RadServer Configuration
# ==============================================================================

# Internal config schema version (do not edit manually).
config_version = {config_version}

[network]
# IP address to listen on ("0.0.0.0" = all interfaces, "127.0.0.1" = local only).
server_ip = {server_ip:?}
# Port the server listens on.
server_port = {server_port}
# Enable TCP Fast Open on Linux listeners.
tcp_fast_open = {tcp_fast_open}
# Packet compression threshold in bytes (-1 = disabled, 256 = vanilla default).
compression_threshold = {compression_threshold}

[status]
# Message of the Day shown in the Minecraft server list.
motd = {motd:?}
# Optional path to a 64x64 PNG server icon (server-icon.png).
favicon_path = {favicon_path:?}
# Maximum number of players allowed online at once.
max_players = {max_players}
# Respond to server list ping requests (false hides server status).
enable_status = {enable_status}
# Hide online player count and player list sample in server list pings.
hide_online_players = {hide_online_players}

[world]
# World folder name (vanilla: level-name).
level_name = {level_name:?}
# World generator: "flat" or "seeded".
world_type = {world_type:?}
# Seed used when world_type = "seeded" (0 = random/default).
world_seed = {world_seed}
# Maximum world border radius in blocks (1..=29999984).
max_world_size = {max_world_size}
# Render distance sent to clients in chunks (2..=16).
view_distance = {view_distance}
# Periodic world autosave interval in seconds (0 = disabled).
autosave_interval_secs = {autosave}

[gameplay]
# Default game mode: "survival" | "creative" | "adventure" | "spectator"
game_mode = {game_mode:?}
# Force players back into the default game_mode on every join.
force_gamemode = {force_gamemode}
# Game difficulty: "peaceful" | "easy" | "normal" | "hard"
difficulty = {difficulty:?}
# Hardcore mode (forces Hard difficulty and switches dead players to Spectator).
hardcore = {hardcore}
# Allow player-versus-player combat.
pvp = {pvp}
# Simulation profile: "balanced" (default, optimised; exploits off) or
# "vanilla" (tick-exact rules incl. full fluid table and headless pistons).
simulation_profile = {simulation_profile:?}
# Protected radius around spawn for non-operators in blocks (0 = disabled).
spawn_protection = {spawn_protection}
# Target server tick rate (vanilla default = 20).
tps = {tps}
# Maximum number of active mobs in the world.
max_mobs = {max_mobs}

[spawn]
spawn_x = {spawn_x}
spawn_y = {spawn_y}
spawn_z = {spawn_z}

[players]
# Note: Manage operators in-game or via console with `/op <player>` (ops.json).
# Kick online non-whitelisted players when the whitelist is enabled or reloaded.
enforce_whitelist = {enforce_whitelist}
# Default operator permission level (1..=4).
op_permission_level = {op_level}
# Minutes before an idle player is kicked (0 = disabled).
player_idle_timeout = {idle_timeout}
# Server brand shown on the client F3 debug screen.
brand = {brand:?}

[forwarding]
# Forwarding expected from RadProxy / Velocity:
#   "none" | "legacy" (BungeeCord) | "bungeeguard" | "modern" (Velocity)
forwarding_mode = {forwarding:?}
# Shared secret for "modern" or "bungeeguard" forwarding (must match proxy.toml).
forwarding_secret = {forwarding_secret:?}

[timeouts]
# Maximum uncompressed packet size in bytes (hard maximum 8388608 = 8 MiB; larger values are rejected at startup).
max_packet_size = {max_packet_size}
# Process-global queued outbound byte budget across all players (1048576..=17179869184, at least max_packet_size).
max_global_outbound_bytes = {max_global_outbound_bytes}
# Maximum concurrent connections/logins (1..=1024, slot held for the whole connection); further connections are rejected immediately.
max_concurrent_logins = {max_concurrent_logins}
login_timeout_secs = {login_timeout}
forwarding_timeout_secs = {forwarding_timeout}
configuration_timeout_secs = {config_timeout}
play_read_timeout_secs = {play_timeout}
"#,
        config_version = file.config_version,
        server_ip = server_ip,
        server_port = server_port,
        tcp_fast_open = file.tcp_fast_open,
        compression_threshold = file.compression_threshold,
        forwarding = forwarding,
        forwarding_secret = file.forwarding_secret,
        motd = file.motd,
        favicon_path = file.favicon_path,
        max_players = file.max_players,
        enable_status = file.enable_status,
        hide_online_players = file.hide_online_players,
        level_name = file.level_name,
        world_type = file.world_type,
        world_seed = file.world_seed,
        max_world_size = file.max_world_size,
        view_distance = file.view_distance,
        tps = file.tps,
        game_mode = format_game_mode_name(file.game_mode),
        force_gamemode = file.force_gamemode,
        difficulty = format_difficulty_name(file.difficulty),
        hardcore = file.hardcore,
        pvp = file.pvp,
        simulation_profile = file.simulation_profile.as_str(),
        spawn_x = file.spawn_x,
        spawn_y = file.spawn_y,
        spawn_z = file.spawn_z,
        spawn_protection = file.spawn_protection,
        max_mobs = file.max_mobs,
        autosave = file.autosave_interval_secs,
        enforce_whitelist = file.enforce_whitelist,
        op_level = file.op_permission_level,
        idle_timeout = file.player_idle_timeout,
        brand = file.brand,
        max_packet_size = file.max_packet_size,
        max_global_outbound_bytes = file.max_global_outbound_bytes,
        max_concurrent_logins = file.max_concurrent_logins,
        login_timeout = file.login_timeout_secs,
        forwarding_timeout = file.forwarding_timeout_secs,
        config_timeout = file.configuration_timeout_secs,
        play_timeout = file.play_read_timeout_secs,
    );
    if let Some(ref metrics) = file.metrics_bind_addr {
        out.push_str(&format!("\n[metrics]\nmetrics_bind_addr = {metrics:?}\n"));
    } else {
        out.push_str("\n[metrics]\n# metrics_bind_addr = \"127.0.0.1:9102\"\n");
    }
    if let Some(ref token) = file.metrics_token {
        out.push_str(&format!("metrics_token = {token:?}\n"));
    } else {
        out.push_str(
            "# metrics_token = \"...\"  # Optional Bearer token required on /metrics (Authorization: Bearer <token>)\n",
        );
    }
    if !file.admins.is_empty() || file.white_list.is_some() {
        out.push_str("\n[security]\n");
        if !file.admins.is_empty() {
            let admins: Vec<String> = file.admins.iter().map(|a| format!("{a:?}")).collect();
            out.push_str(&format!("admins = [{}]\n", admins.join(", ")));
        }
        if let Some(wl) = file.white_list {
            out.push_str(&format!("white_list = {wl}\n"));
        }
    } else {
        out.push_str("\n[security]\n# white_list = false\n");
    }
    out.push_str(&format!(
        "\n[world_extra]\n{}",
        if let Some(sim) = file.simulation_distance {
            format!("simulation_distance = {sim}\n")
        } else {
            "# simulation_distance = 10\n".to_owned()
        }
    ));
    if let Some(ref lobby) = file.lobby_server {
        out.push_str(&format!("\n[proxy_links]\nlobby_server = {lobby:?}\n"));
    } else {
        out.push_str("\n[proxy_links]\n# lobby_server = \"lobby\"\n");
    }
    out.push_str(&format!(
        "\n[radon]\n# Allow signed native .radon payloads (in-process libraries run with the server's privileges;\n# default false keeps them skipped even when correctly signed).\nallow_native_radons = {}\n",
        file.allow_native_radons
    ));
    if file.trusted_radon_keys.is_empty() {
        out.push_str("# trusted_radon_keys = [\"key-id:<64 hex chars of the Ed25519 public key>\"]. Required to verify signed native .radon packages.\n");
    } else {
        let keys: Vec<String> = file
            .trusted_radon_keys
            .iter()
            .map(|k| format!("{k:?}"))
            .collect();
        out.push_str(&format!("trusted_radon_keys = [{}]\n", keys.join(", ")));
    }
    out
}

fn extra_config_path(path: &Path) -> Result<std::path::PathBuf, String> {
    let legacy = path.with_file_name("radserver-extra.properties");
    let current = path
        .with_file_name("config")
        .join("radserver-extra.properties");
    match (legacy.exists(), current.exists()) {
        (true, true) => Err(format!(
            "both {} and {} exist; remove the duplicate after checking its values",
            legacy.display(),
            current.display()
        )),
        (true, false) => Ok(legacy),
        _ => Ok(current),
    }
}

// Properties values are UTF-8. Backslashes escape backslash, newline, carriage
// return and tab; other characters, including ':' and '=', are literal values.
fn escape_property(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    let leading = escaped.len() - escaped.trim_start_matches(' ').len();
    let trailing = escaped.trim_start_matches(' ').len() - escaped.trim_matches(' ').len();
    if leading == escaped.len() {
        return "\\u0020".repeat(leading);
    }
    format!(
        "{}{}{}",
        "\\u0020".repeat(leading),
        &escaped[leading..escaped.len() - trailing],
        "\\u0020".repeat(trailing)
    )
}
fn unescape_property(value: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('u') => {
                let digits: String = chars.by_ref().take(4).collect();
                if digits.len() != 4 {
                    return Err("incomplete Unicode escape".into());
                }
                let value =
                    u32::from_str_radix(&digits, 16).map_err(|_| "invalid Unicode escape")?;
                out.push(char::from_u32(value).ok_or("invalid Unicode scalar")?);
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => return Err("trailing escape in property value".into()),
        }
    }
    Ok(out)
}
fn write_properties(file: &ServerConfigFile) -> Result<String, String> {
    write_properties_group(file, false)
}
fn write_extra_properties(file: &ServerConfigFile) -> Result<String, String> {
    write_properties_group(file, true)
}
fn is_extra_property(key: &str) -> bool {
    matches!(
        key,
        "config_version"
            | "forwarding_mode"
            | "forwarding_secret"
            | "tps"
            | "spawn_x"
            | "spawn_y"
            | "spawn_z"
            | "brand"
            | "welcome_message"
            | "lobby_server"
            | "max_packet_size"
            | "compression_threshold"
            | "max_global_outbound_bytes"
            | "max_concurrent_logins"
            | "tcp_fast_open"
            | "metrics_bind_addr"
            | "metrics_token"
            | "login_timeout_secs"
            | "forwarding_timeout_secs"
            | "allow_direct_lan"
            | "configuration_timeout_secs"
            | "play_read_timeout_secs"
            | "admins"
            | "max_mobs"
            | "autosave_interval_secs"
            | "world_type"
            | "allow_native_radons"
            | "trusted_radon_keys"
    )
}
fn write_properties_group(file: &ServerConfigFile, extra: bool) -> Result<String, String> {
    let value = serde_json::to_value(file).map_err(|e| e.to_string())?;
    let map = value.as_object().ok_or("invalid configuration")?;
    let mut output = String::from("# RadServer configuration. UTF-8, key=value.\n");
    let sections: &[(&str, &[&str])] = if extra {
        &[
            ("Version", &["config_version"]),
            (
                "Proxy forwarding",
                &["forwarding_mode", "forwarding_secret", "allow_direct_lan"],
            ),
            (
                "Network limits and timeouts",
                &[
                    "max_packet_size",
                    "compression_threshold",
                    "max_global_outbound_bytes",
                    "max_concurrent_logins",
                    "tcp_fast_open",
                    "metrics_bind_addr",
                    "metrics_token",
                    "login_timeout_secs",
                    "forwarding_timeout_secs",
                    "configuration_timeout_secs",
                    "play_read_timeout_secs",
                ],
            ),
            ("Server tick and saving", &["tps", "autosave_interval_secs"]),
            (
                "World and spawn",
                &["world_type", "spawn_x", "spawn_y", "spawn_z", "max_mobs"],
            ),
            ("Messages and lobby", &["brand", "lobby_server"]),
            ("Legacy administrators", &["admins"]),
            ("Radons", &["allow_native_radons", "trusted_radon_keys"]),
        ]
    } else {
        &[
            ("Network", &["bind_addr"]),
            (
                "Server list",
                &[
                    "motd",
                    "favicon_path",
                    "enable_status",
                    "hide_online_players",
                    "max_players",
                ],
            ),
            (
                "Access",
                &["white_list", "enforce_whitelist", "op_permission_level"],
            ),
            ("World", &["level_name", "world_seed", "max_world_size"]),
            ("Distances", &["view_distance", "simulation_distance"]),
            (
                "Gameplay",
                &[
                    "game_mode",
                    "force_gamemode",
                    "difficulty",
                    "hardcore",
                    "pvp",
                    "simulation_profile",
                    "spawn_protection",
                    "player_idle_timeout",
                ],
            ),
        ]
    };
    let mut included = std::collections::HashSet::new();
    for (heading, keys) in sections {
        output.push_str(&format!("\n# {heading}\n"));
        for &key in *keys {
            let value = map
                .get(key)
                .ok_or_else(|| format!("unknown configured property {key}"))?;
            if is_extra_property(key) != extra || !included.insert(key) {
                return Err(format!("invalid configuration section for {key}"));
            }
            if value.is_null() {
                continue;
            }
            if key == "bind_addr" {
                let addr: SocketAddr = file
                    .bind_addr
                    .parse()
                    .map_err(|e| format!("invalid bind address: {e}"))?;
                output.push_str(&format!(
                    "server-ip={}\nserver-port={}\n",
                    addr.ip(),
                    addr.port()
                ));
                continue;
            }
            let text = if key == "game_mode" {
                match file.game_mode {
                0 => "survival",
                1 => "creative",
                2 => "adventure",
                3 => "spectator",
                _ => {
                    return Err(format!(
                        "invalid game-mode {}; expected survival, creative, adventure or spectator",
                        file.game_mode
                    ));
                }
            }
            .to_owned()
            } else if key == "difficulty" {
                match file.difficulty {
                    0 => "peaceful",
                    1 => "easy",
                    2 => "normal",
                    3 => "hard",
                    _ => return Err(format!("invalid difficulty {}", file.difficulty)),
                }
                .to_owned()
            } else {
                match value {
                    serde_json::Value::String(s) => escape_property(s),
                    serde_json::Value::Array(items) => items
                        .iter()
                        .map(|v| v.as_str().ok_or("invalid list item"))
                        .collect::<Result<Vec<_>, _>>()?
                        .join(","),
                    _ => value.to_string(),
                }
            };
            let property = if key == "world_seed" {
                "level-seed".to_owned()
            } else if key == "game_mode" {
                "gamemode".to_owned()
            } else {
                key.replace('_', "-")
            };
            output.push_str(&format!("{property}={text}\n"));
        }
    }
    if let Some(key) = map
        .keys()
        .find(|key| is_extra_property(key) == extra && !included.contains(key.as_str()))
    {
        return Err(format!("property {key} has no configuration section"));
    }
    Ok(output)
}
fn read_properties(raw: &str) -> Result<ServerConfigFile, String> {
    let defaults = serde_json::to_value(ServerConfigFile::default()).map_err(|e| e.to_string())?;
    let defaults = defaults.as_object().ok_or("invalid configuration")?;
    let mut values = serde_json::Map::new();
    let mut server_ip: Option<String> = None;
    let mut server_port: Option<u16> = None;
    for (index, line) in raw.lines().enumerate() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let (key, raw_value) = line
            .split_once('=')
            .ok_or_else(|| format!("line {}: expected key=value", index + 1))?;
        let key = key.trim().replace('-', "_");
        if key == "server_ip" || key == "server_port" {
            let value = unescape_property(raw_value.trim())?;
            if key == "server_ip" {
                if server_ip.replace(value).is_some() {
                    return Err("duplicate server-ip".into());
                }
            } else {
                let port = value.parse::<u16>().map_err(|_| "invalid server-port")?;
                if server_port.replace(port).is_some() {
                    return Err("duplicate server-port".into());
                }
            }
            continue;
        }
        let key = if key == "gamemode" {
            "game_mode".to_owned()
        } else if key == "level_seed" {
            "world_seed".to_owned()
        } else {
            key
        };
        if key.starts_with("auto_update")
            || key.starts_with("auto-update")
            || key == "version"
            || key.starts_with("version-")
            || key.starts_with("version_")
            || key == "minecraft-version"
        {
            continue;
        }
        let default = defaults
            .get(&key)
            .ok_or_else(|| format!("line {}: unknown property {key}", index + 1))?;
        if values.contains_key(&key) {
            return Err(format!("line {}: duplicate property {key}", index + 1));
        }
        let value = unescape_property(raw_value.trim())?;
        let parsed = if key == "game_mode" {
            let mode = match value.to_ascii_lowercase().as_str() {
                "survival" | "0" => 0,
                "creative" | "1" => 1,
                "adventure" | "2" => 2,
                "spectator" | "3" => 3,
                _ => {
                    return Err(format!(
                        "invalid game-mode '{value}'; expected survival, creative, adventure or spectator"
                    ));
                }
            };
            serde_json::Value::from(mode)
        } else if key == "difficulty" {
            serde_json::Value::String(value)
        } else if default.is_boolean() || key == "white_list" {
            serde_json::Value::Bool(
                value
                    .parse::<bool>()
                    .map_err(|_| format!("invalid boolean for {key}"))?,
            )
        } else if default.is_number() {
            serde_json::from_str::<serde_json::Value>(&value)
                .map_err(|e| format!("invalid number for {key}: {e}"))?
        } else if default.is_array() {
            serde_json::Value::Array(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(|v| serde_json::Value::String(v.to_owned()))
                    .collect(),
            )
        } else {
            serde_json::Value::String(value)
        };
        values.insert(key, parsed);
    }
    if server_ip.is_some() || server_port.is_some() {
        if values.contains_key("bind_addr") {
            return Err("bind-addr conflicts with server-ip/server-port".into());
        }
        let default: SocketAddr = ServerConfigFile::default()
            .bind_addr
            .parse()
            .map_err(|e| format!("invalid default address: {e}"))?;
        let ip = match server_ip.as_deref() {
            Some("") => "0.0.0.0".parse(),
            Some(ip) => ip.parse(),
            None => Ok(default.ip()),
        }
        .map_err(|_| "invalid server-ip")?;
        values.insert(
            "bind_addr".into(),
            serde_json::Value::String(
                SocketAddr::new(ip, server_port.unwrap_or(default.port())).to_string(),
            ),
        );
    }
    serde_json::from_value(serde_json::Value::Object(values)).map_err(|e| e.to_string())
}

fn migrate_legacy_server_config(file: &mut ServerConfigFile) -> bool {
    let mut changed = false;
    if file.config_version < SERVER_CONFIG_VERSION {
        file.config_version = SERVER_CONFIG_VERSION;
        changed = true;
    }
    let is_legacy_pair =
        file.server_ip.as_deref() == Some("127.0.0.1") && file.server_port == Some(25567);
    let is_legacy_bind = file.bind_addr == "127.0.0.1:25567"
        && (file.server_ip.is_none() || file.server_ip.as_deref() == Some("127.0.0.1"))
        && (file.server_port.is_none() || file.server_port == Some(25567));
    if is_legacy_pair || is_legacy_bind {
        file.bind_addr = "127.0.0.1:25565".into();
        file.server_ip = None;
        file.server_port = None;
        changed = true;
    }
    let wt = file.world_type.trim();
    if wt.is_empty() || wt.eq_ignore_ascii_case("default") || wt.eq_ignore_ascii_case("normal") {
        file.world_type = "seeded".into();
        changed = true;
    }
    changed
}

/// Parses a Mojang `level-seed` string: empty -> `None`, integer -> `Some(n)`, else Java `String::hashCode`.
#[must_use]
pub fn parse_vanilla_seed(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return Some(n);
    }
    let mut h: i32 = 0;
    for unit in trimmed.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(i32::from(unit));
    }
    Some(i64::from(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticated_forwarding_requires_nonempty_secret() {
        for mode in [
            ServerForwardingMode::Modern,
            ServerForwardingMode::BungeeGuard,
        ] {
            let file = ServerConfigFile {
                forwarding_mode: mode,
                forwarding_secret: String::new(),
                ..Default::default()
            };
            assert!(ServerConfig::from_file_struct(file).is_err());
        }
    }

    #[test]
    fn rejects_non_finite_spawn_and_null_in_world_directory() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for axis in 0..3 {
                let mut file = ServerConfigFile::default();
                match axis {
                    0 => file.spawn_x = value,
                    1 => file.spawn_y = value,
                    _ => file.spawn_z = value,
                }
                assert!(ServerConfig::from_file_struct(file).is_err());
            }
        }
        let file = ServerConfigFile {
            level_name: "world\0hidden".into(),
            ..Default::default()
        };
        assert!(ServerConfig::from_file_struct(file).is_err());
    }

    #[test]
    fn properties_migrate_legacy_without_overwriting_and_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "rad-properties-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("radserver.toml");
        let original = "bind_addr = \"127.0.0.1:25642\"\nmotd = \"Test # = hi\"\ngame_mode = 1\nadmins = [\"Alice\", \"Bob\"]\n";
        std::fs::write(&legacy, original).unwrap();
        let path = dir.join("rad.properties");
        let migrated = ServerConfig::load_or_create(&path).unwrap();
        assert_eq!(migrated.bind_addr.port(), 25642);
        assert_eq!(migrated.motd, "Test # = hi");
        assert_eq!(migrated.game_mode, 1);
        assert!(migrated.admins.contains("alice"));
        let split_reload = ServerConfig::load_or_create(&path).unwrap();
        assert_eq!(split_reload.bind_addr.port(), 25642);
        assert!(split_reload.admins.contains("alice"));
        let current_extra = dir.join("config/radserver-extra.properties");
        let legacy_extra = dir.join("radserver-extra.properties");
        assert!(current_extra.exists());
        std::fs::rename(&current_extra, &legacy_extra).unwrap();
        assert!(
            ServerConfig::load_or_create(&path)
                .unwrap()
                .admins
                .contains("alice")
        );
        std::fs::copy(&legacy_extra, &current_extra).unwrap();
        assert!(
            ServerConfig::load_or_create(&path)
                .unwrap_err()
                .contains("both")
        );
        std::fs::remove_file(&legacy_extra).unwrap();
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), original);
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("server-ip=127.0.0.1"));
        assert!(written.contains("server-port=25642"));
        assert!(written.contains("gamemode=creative"));
        assert!(written.contains("difficulty=normal"));
        std::fs::write(&path, "bind-addr=127.0.0.1:25643\nmotd=Different\n").unwrap();
        let reloaded = ServerConfig::load_or_create(&path).unwrap();
        assert_eq!(reloaded.bind_addr.port(), 25643);
        assert_eq!(reloaded.motd, "Different");
        assert!(read_properties("pvp=maybe").is_err());
        assert!(read_properties("bad-key=1").is_err());
        assert!(read_properties("pvp=true\npvp=false").is_err());
        for (name, expected) in [
            ("survival", 0),
            ("creative", 1),
            ("adventure", 2),
            ("spectator", 3),
            ("1", 1),
            ("CREATIVE", 1),
        ] {
            assert_eq!(
                read_properties(&format!("game-mode={name}"))
                    .unwrap()
                    .game_mode,
                expected
            );
        }
        assert!(read_properties("game-mode=unknown").is_err());
        assert_eq!(read_properties("gamemode=creative").unwrap().game_mode, 1);
        assert!(read_properties("gamemode=creative\ngame-mode=survival").is_err());
        let paper = read_properties("server-ip=\nserver-port=25565\nlevel-seed=42").unwrap();
        assert_eq!(paper.bind_addr, "0.0.0.0:25565");
        assert_eq!(paper.world_seed, 42);
        assert!(read_properties("bind-addr=127.0.0.1:25565\nserver-port=25565").is_err());
        let timeouts = read_properties("login-timeout-secs=20\nforwarding-timeout-secs=6\nconfiguration-timeout-secs=25\nplay-read-timeout-secs=60").unwrap();
        let timeouts = ServerConfig::from_file_struct(timeouts).unwrap();
        assert_eq!(
            (
                timeouts.login_timeout_secs,
                timeouts.forwarding_timeout_secs,
                timeouts.configuration_timeout_secs,
                timeouts.play_read_timeout_secs
            ),
            (20, 6, 25, 60)
        );
        let invalid = read_properties("login-timeout-secs=0").unwrap();
        assert!(ServerConfig::from_file_struct(invalid).is_err());
        let spaced = ServerConfigFile {
            motd: "  Test # = hi  ".into(),
            ..Default::default()
        };
        assert_eq!(
            read_properties(&write_properties(&spaced).unwrap())
                .unwrap()
                .motd,
            spaced.motd
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn direct_login_warning_only_for_none_on_non_loopback_bind() {
        assert!(should_warn_direct_login(
            "0.0.0.0:25565".parse().unwrap(),
            ServerForwardingMode::None
        ));
        assert!(should_warn_direct_login(
            "192.168.1.10:25565".parse().unwrap(),
            ServerForwardingMode::None
        ));
        assert!(!should_warn_direct_login(
            "127.0.0.1:25565".parse().unwrap(),
            ServerForwardingMode::None
        ));
        assert!(!should_warn_direct_login(
            "[::1]:25565".parse().unwrap(),
            ServerForwardingMode::None
        ));
        assert!(!should_warn_direct_login(
            "0.0.0.0:25565".parse().unwrap(),
            ServerForwardingMode::Modern
        ));
    }

    #[test]
    fn default_server_config_validates() {
        let cfg = ServerConfig::from_file_struct(ServerConfigFile::default()).unwrap();
        assert_eq!(cfg.bind_addr, "127.0.0.1:25565".parse().unwrap());
        assert_eq!(cfg.forwarding_mode, ServerForwardingMode::None);
        assert_eq!(cfg.tps, 20);
        assert_eq!(cfg.game_mode, 0);
        assert_eq!(cfg.level_name, "world");
        assert_eq!(cfg.difficulty, 2);
        assert!(cfg.pvp);
        assert!(!cfg.force_gamemode);
        assert_eq!(cfg.white_list, Some(false));
        assert!(!cfg.enforce_whitelist);
        assert_eq!(cfg.op_permission_level, 4);
        assert_eq!(cfg.spawn_protection, 16);
        assert!(cfg.enable_status);
        assert!(!cfg.hide_online_players);
    }

    #[test]
    fn generated_properties_are_grouped_and_preserve_values() {
        let file = ServerConfigFile {
            motd: "Example".into(),
            forwarding_secret: "private value".into(),
            ..Default::default()
        };
        let main = write_properties(&file).unwrap();
        let extra = write_extra_properties(&file).unwrap();
        assert!(main.find("# Network").unwrap() < main.find("# Gameplay").unwrap());
        assert!(
            extra.find("# Proxy forwarding").unwrap() < extra.find("# World and spawn").unwrap()
        );
        let decoded = read_properties(&format!("{main}\n{extra}")).unwrap();
        assert_eq!(decoded.motd, file.motd);
        assert_eq!(decoded.forwarding_secret, file.forwarding_secret);
    }

    #[test]
    fn partial_legacy_toml_and_invalid_configs_are_handled() {
        // Legacy partial config without new 26.3 fields loads cleanly with safe defaults.
        let legacy_toml = r#"
config_version = 1
bind_addr = "127.0.0.1:25577"
motd = "Legacy Hub"
difficulty = "hard"
"#;
        let parsed: ServerConfigFile = toml::from_str(legacy_toml).unwrap();
        let cfg = ServerConfig::from_file_struct(parsed).unwrap();
        assert_eq!(cfg.motd, "Legacy Hub");
        assert_eq!(cfg.difficulty, 3);
        assert_eq!(cfg.white_list, None);
        assert_eq!(cfg.op_permission_level, 4);
        assert_eq!(cfg.level_name, "world");

        // Invalid op_permission_level
        let bad_op = ServerConfigFile {
            op_permission_level: 5,
            ..Default::default()
        };
        assert!(
            ServerConfig::from_file_struct(bad_op)
                .unwrap_err()
                .contains("op_permission_level")
        );

        // Invalid level_name traversal
        let bad_lvl = ServerConfigFile {
            level_name: "../escape".into(),
            ..Default::default()
        };
        assert!(
            ServerConfig::from_file_struct(bad_lvl)
                .unwrap_err()
                .contains("level_name")
        );

        // Invalid spawn_protection
        let bad_sp = ServerConfigFile {
            spawn_protection: -1,
            ..Default::default()
        };
        assert!(
            ServerConfig::from_file_struct(bad_sp)
                .unwrap_err()
                .contains("spawn_protection")
        );

        // Invalid difficulty string
        let bad_diff: Result<ServerConfigFile, _> = toml::from_str("difficulty = \"impossible\"");
        assert!(bad_diff.is_err());
    }

    #[test]
    fn simulation_distance_is_independent_validated_and_backward_compatible() {
        // 1. Independent view-distance and simulation-distance in rad.properties
        let props = "\
server-ip=127.0.0.1
server-port=25567
view-distance=8
simulation-distance=3
";
        let file = read_properties(props).unwrap();
        let cfg = ServerConfig::from_file_struct(file.clone()).unwrap();
        assert_eq!(cfg.view_distance, 8);
        assert_eq!(cfg.simulation_distance, 3);
        let written = write_properties(&file).unwrap();
        assert!(written.contains("# Distances\nview-distance=8\nsimulation-distance=3\n"));

        // 2. Omitted simulation-distance in legacy config inherits view-distance
        let legacy_props = "\
server-ip=127.0.0.1
server-port=25567
view-distance=6
";
        let legacy_cfg =
            ServerConfig::from_file_struct(read_properties(legacy_props).unwrap()).unwrap();
        assert_eq!(legacy_cfg.view_distance, 6);
        assert_eq!(legacy_cfg.simulation_distance, 6);

        // 3. Invalid values rejected
        for bad in ["0", "1", "33", "-2", "abc"] {
            let bad_props = format!("view-distance=4\nsimulation-distance={bad}\n");
            let parsed = read_properties(&bad_props).and_then(ServerConfig::from_file_struct);
            assert!(
                parsed.is_err(),
                "simulation-distance={bad} must fail validation"
            );
        }
    }

    #[test]
    fn hardcore_idle_timeout_and_max_world_size_parse_and_validate() {
        let props = "\
hardcore=true
difficulty=peaceful
player-idle-timeout=15
max-world-size=500
";
        let file = read_properties(props).unwrap();
        let cfg = ServerConfig::from_file_struct(file.clone()).unwrap();
        assert!(cfg.hardcore);
        assert_eq!(
            cfg.difficulty, 3,
            "hardcore must force difficulty to Hard (3)"
        );
        assert_eq!(cfg.player_idle_timeout, 15);
        assert_eq!(cfg.max_world_size, 500);

        let written = write_properties(&file).unwrap();
        assert!(written.contains("hardcore=true"));
        assert!(written.contains("player-idle-timeout=15"));
        assert!(written.contains("max-world-size=500"));

        let bad_idle =
            read_properties("player-idle-timeout=-5\n").and_then(ServerConfig::from_file_struct);
        assert!(bad_idle.is_err());

        let clamped_world = read_properties("max-world-size=999999999\n")
            .and_then(ServerConfig::from_file_struct)
            .unwrap();
        assert_eq!(clamped_world.max_world_size, 29_999_984);
    }

    #[test]
    fn migrates_legacy_127_0_0_1_25567_server_toml_to_loopback_25565() {
        let dir = std::env::temp_dir().join(format!("radserver-cfg-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("server.toml");
        std::fs::write(
            &path,
            "server_ip = \"127.0.0.1\"\nserver_port = 25567\nmotd = \"Custom MOTD\"\n",
        )
        .unwrap();

        let cfg = ServerConfig::load_or_create(&path).unwrap();
        assert_eq!(cfg.bind_addr, "127.0.0.1:25565".parse().unwrap());
        assert_eq!(cfg.motd, "Custom MOTD");

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(!rewritten.contains("25567"));

        let custom_path = dir.join("custom.toml");
        std::fs::write(
            &custom_path,
            "server_ip = \"127.0.0.1\"\nserver_port = 25599\n",
        )
        .unwrap();
        let custom_cfg = ServerConfig::load_or_create(&custom_path).unwrap();
        assert_eq!(custom_cfg.bind_addr, "127.0.0.1:25599".parse().unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_toml_roundtrip_accepts_string_and_numeric_game_mode_and_difficulty() {
        let def = ServerConfigFile::default();
        assert_eq!(def.game_mode, 0);
        let toml_text = write_server_toml(&def);
        let parsed = parse_server_toml(&toml_text).unwrap();
        assert_eq!(parsed.game_mode, 0);

        let str_cfg =
            parse_server_toml("game_mode = \"adventure\"\ndifficulty = \"hard\"\n").unwrap();
        assert_eq!(str_cfg.game_mode, 2);
        assert_eq!(str_cfg.difficulty, 3);

        let num_cfg = parse_server_toml("game_mode = 1\ndifficulty = 2\n").unwrap();
        assert_eq!(num_cfg.game_mode, 1);
        assert_eq!(num_cfg.difficulty, 2);
    }

    #[test]
    fn migrates_v1_server_toml_to_v2_without_duplicate_banner() {
        let dir = std::env::temp_dir().join(format!("radserver-cfg-v2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let fresh = write_server_toml(&ServerConfigFile::default());
        assert!(fresh.contains("config_version = 3"));
        assert!(fresh.contains("server_ip = \"127.0.0.1\""));
        assert!(fresh.contains("server_port = 25565"));
        assert!(fresh.contains("game_mode = \"survival\""));
        assert!(fresh.contains("difficulty = \"normal\""));
        assert!(!fresh.contains("welcome_message"));
        assert_eq!(
            fresh
                .matches("# server.toml — RadServer Configuration")
                .count(),
            1
        );
        assert_eq!(parse_server_toml(&fresh).unwrap().config_version, 3);

        let path = dir.join("server.toml");
        std::fs::write(
            &path,
            "config_version = 1\nserver_ip = \"127.0.0.1\"\nserver_port = 25567\ngame_mode = 2\nwelcome_message = \"old\"\nmotd = \"Keep Me\"\n",
        )
        .unwrap();

        let loaded = ServerConfig::load_or_create(&path).unwrap();
        assert_eq!(loaded.bind_addr, "127.0.0.1:25565".parse().unwrap());
        assert_eq!(loaded.game_mode, 2);
        assert_eq!(loaded.motd, "Keep Me");

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(rewritten.contains("config_version = 3"));
        assert!(rewritten.contains("game_mode = \"adventure\""));
        assert!(!rewritten.contains("welcome_message"));
        assert!(!rewritten.contains("25567"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn world_type_normalizes_default_and_normal_to_seeded_and_parses_seeds() {
        assert_eq!(default_world_type(), "seeded");
        let mut f1 = ServerConfigFile {
            world_type: "default".into(),
            ..Default::default()
        };
        assert!(migrate_legacy_server_config(&mut f1));
        assert_eq!(f1.world_type, "seeded");

        let mut f2 = ServerConfigFile {
            world_type: "NORMAL".into(),
            ..Default::default()
        };
        assert!(migrate_legacy_server_config(&mut f2));
        assert_eq!(f2.world_type, "seeded");

        assert_eq!(parse_vanilla_seed("  "), None);
        assert_eq!(parse_vanilla_seed("123456789"), Some(123_456_789));
        assert_eq!(parse_vanilla_seed("RadByte"), parse_vanilla_seed("RadByte"));
    }

    #[test]
    fn packet_size_hard_ceiling_and_network_limits_validate() {
        // Defaults are conservative and within every bound.
        let cfg = ServerConfig::from_file_struct(ServerConfigFile::default()).unwrap();
        assert_eq!(cfg.max_packet_size, 2 * 1024 * 1024);
        assert_eq!(
            cfg.max_global_outbound_bytes,
            DEFAULT_MAX_GLOBAL_OUTBOUND_BYTES
        );
        assert_eq!(cfg.max_concurrent_logins, DEFAULT_MAX_CONCURRENT_LOGINS);
        assert_eq!(
            HARD_MAX_PACKET_SIZE_BYTES,
            rad_core::codec::DEFAULT_MAX_UNCOMPRESSED_SIZE
        );

        // Exactly at the hard ceiling is accepted; one byte over is not,
        // with an error naming the field and the ceiling.
        let at_ceiling = ServerConfigFile {
            max_packet_size: HARD_MAX_PACKET_SIZE_BYTES,
            max_global_outbound_bytes: HARD_MAX_PACKET_SIZE_BYTES,
            ..Default::default()
        };
        assert_eq!(
            ServerConfig::from_file_struct(at_ceiling)
                .unwrap()
                .max_packet_size,
            HARD_MAX_PACKET_SIZE_BYTES
        );
        let over_ceiling = ServerConfigFile {
            max_packet_size: HARD_MAX_PACKET_SIZE_BYTES + 1,
            ..Default::default()
        };
        let err = ServerConfig::from_file_struct(over_ceiling).unwrap_err();
        assert!(err.contains("max_packet_size"), "{err}");
        assert!(
            err.contains(&HARD_MAX_PACKET_SIZE_BYTES.to_string()),
            "{err}"
        );
        assert!(err.contains("hard maximum"), "{err}");

        // The historical floor clamp is preserved for tiny values.
        let tiny = ServerConfigFile {
            max_packet_size: 1,
            ..Default::default()
        };
        assert_eq!(
            ServerConfig::from_file_struct(tiny)
                .unwrap()
                .max_packet_size,
            MIN_PACKET_SIZE_BYTES
        );

        // Global outbound budget: range and at-least-one-packet rules.
        for bad_global in [0, MIN_GLOBAL_OUTBOUND_BYTES - 1] {
            let file = ServerConfigFile {
                max_global_outbound_bytes: bad_global,
                ..Default::default()
            };
            assert!(
                ServerConfig::from_file_struct(file)
                    .unwrap_err()
                    .contains("max_global_outbound_bytes")
            );
        }
        let huge_global = ServerConfigFile {
            max_global_outbound_bytes: HARD_MAX_GLOBAL_OUTBOUND_BYTES + 1,
            ..Default::default()
        };
        assert!(ServerConfig::from_file_struct(huge_global).is_err());
        let smaller_than_packet = ServerConfigFile {
            max_packet_size: HARD_MAX_PACKET_SIZE_BYTES,
            max_global_outbound_bytes: 4 * 1024 * 1024,
            ..Default::default()
        };
        assert!(
            ServerConfig::from_file_struct(smaller_than_packet)
                .unwrap_err()
                .contains("at least max_packet_size")
        );

        // Concurrent login cap: 1..=1024 only.
        for bad_logins in [0, HARD_MAX_CONCURRENT_LOGINS + 1] {
            let file = ServerConfigFile {
                max_concurrent_logins: bad_logins,
                ..Default::default()
            };
            assert!(
                ServerConfig::from_file_struct(file)
                    .unwrap_err()
                    .contains("max_concurrent_logins")
            );
        }
        for ok_logins in [1, HARD_MAX_CONCURRENT_LOGINS] {
            let file = ServerConfigFile {
                max_concurrent_logins: ok_logins,
                ..Default::default()
            };
            assert_eq!(
                ServerConfig::from_file_struct(file)
                    .unwrap()
                    .max_concurrent_logins,
                ok_logins
            );
        }
    }

    #[test]
    fn network_limits_roundtrip_through_properties_and_toml() {
        // Properties (rad.properties + extra file grouping).
        let file = ServerConfigFile {
            max_global_outbound_bytes: 64 * 1024 * 1024,
            max_concurrent_logins: 7,
            ..Default::default()
        };
        let extra = write_extra_properties(&file).unwrap();
        assert!(
            extra.contains("max-global-outbound-bytes=67108864"),
            "{extra}"
        );
        assert!(extra.contains("max-concurrent-logins=7"), "{extra}");
        let decoded = read_properties(&extra).unwrap();
        assert_eq!(decoded.max_global_outbound_bytes, 64 * 1024 * 1024);
        assert_eq!(decoded.max_concurrent_logins, 7);
        let cfg = ServerConfig::from_file_struct(decoded).unwrap();
        assert_eq!(cfg.max_global_outbound_bytes, 64 * 1024 * 1024);
        assert_eq!(cfg.max_concurrent_logins, 7);

        // Over-ceiling values arriving via properties are rejected by
        // validation (not clamped).
        let bad = read_properties(&format!(
            "max-packet-size={}\n",
            HARD_MAX_PACKET_SIZE_BYTES + 1
        ))
        .unwrap();
        assert!(ServerConfig::from_file_struct(bad).is_err());

        // TOML writer emits the keys and they parse back.
        let toml_text = write_server_toml(&file);
        assert!(toml_text.contains("max_global_outbound_bytes = 67108864"));
        assert!(toml_text.contains("max_concurrent_logins = 7"));
        let parsed = parse_server_toml(&toml_text).unwrap();
        assert_eq!(parsed.max_global_outbound_bytes, 64 * 1024 * 1024);
        assert_eq!(parsed.max_concurrent_logins, 7);
    }

    #[test]
    fn metrics_token_roundtrips_toml_and_properties_and_empty_means_none() {
        // Properties: generic writer/reader (extra file grouping),
        // emitted as `metrics-token=...` only when set.
        let file = ServerConfigFile {
            metrics_token: Some("s3cret".into()),
            ..Default::default()
        };
        let extra = write_extra_properties(&file).unwrap();
        assert!(extra.contains("metrics-token=s3cret"), "{extra}");
        let decoded = read_properties(&extra).unwrap();
        assert_eq!(decoded.metrics_token.as_deref(), Some("s3cret"));
        let cfg = ServerConfig::from_file_struct(decoded).unwrap();
        assert_eq!(cfg.metrics_token.as_deref(), Some("s3cret"));

        // TOML: emitted under [metrics] when set, commented hint when not.
        let toml_text = write_server_toml(&file);
        assert!(
            toml_text.contains("metrics_token = \"s3cret\""),
            "{toml_text}"
        );
        assert_eq!(
            parse_server_toml(&toml_text)
                .unwrap()
                .metrics_token
                .as_deref(),
            Some("s3cret")
        );
        let default_toml = write_server_toml(&ServerConfigFile::default());
        assert!(default_toml.contains("# metrics_token = \"...\""));
        assert_eq!(
            parse_server_toml(&default_toml).unwrap().metrics_token,
            None
        );

        // An empty configured token normalizes to None (unauthenticated).
        let empty = read_properties("metrics-token=\n").unwrap();
        assert_eq!(
            ServerConfig::from_file_struct(empty).unwrap().metrics_token,
            None
        );
    }

    #[test]
    fn radon_trusted_keys_roundtrip_and_validate() {
        let hex_key = "ab".repeat(32); // 64 hex chars -> 32 bytes of 0xab
        let entry = format!("ci-signer:{hex_key}");
        let file = ServerConfigFile {
            allow_native_radons: true,
            trusted_radon_keys: vec![entry.clone()],
            ..Default::default()
        };

        // TOML roundtrip through [radon].
        let toml_text = write_server_toml(&file);
        assert!(toml_text.contains("[radon]"), "{toml_text}");
        assert!(
            toml_text.contains("allow_native_radons = true"),
            "{toml_text}"
        );
        assert!(toml_text.contains(&format!("\"{entry}\"")), "{toml_text}");
        let parsed = parse_server_toml(&toml_text).unwrap();
        assert!(parsed.allow_native_radons);
        assert_eq!(parsed.trusted_radon_keys, vec![entry.clone()]);
        let cfg = ServerConfig::from_file_struct(parsed).unwrap();
        assert!(cfg.allow_native_radons);
        assert_eq!(
            cfg.trusted_radon_keys,
            vec![("ci-signer".to_owned(), [0xAB; 32])]
        );

        // Properties roundtrip (flat comma-joined list in the extra file).
        let extra = write_extra_properties(&file).unwrap();
        assert!(extra.contains("allow-native-radons=true"), "{extra}");
        assert!(extra.contains(&entry), "{extra}");
        let decoded = read_properties(&extra).unwrap();
        assert!(decoded.allow_native_radons);
        assert_eq!(decoded.trusted_radon_keys, vec![entry.clone()]);
        let cfg = ServerConfig::from_file_struct(decoded).unwrap();
        assert_eq!(cfg.trusted_radon_keys.len(), 1);

        // Defaults: native denied, no trusted keys, hints in TOML.
        let default_cfg = ServerConfig::from_file_struct(ServerConfigFile::default()).unwrap();
        assert!(!default_cfg.allow_native_radons);
        assert!(default_cfg.trusted_radon_keys.is_empty());
        let default_toml = write_server_toml(&ServerConfigFile::default());
        assert!(default_toml.contains("# trusted_radon_keys = ["));
        assert!(default_toml.contains("allow_native_radons = false"));

        // Invalid entries fail validation at load (not silently skipped).
        for bad in [
            "no-colon-here".to_owned(),
            format!("ci-signer:{}", "ab".repeat(31)), // 62 hex chars
            format!("ci-signer:{}", "zz".repeat(32)), // non-hex
            format!("bad id:{}", "ab".repeat(32)),    // invalid signer id
            ":".to_owned(),
        ] {
            let bad_file = ServerConfigFile {
                trusted_radon_keys: vec![bad.clone()],
                ..Default::default()
            };
            assert!(
                ServerConfig::from_file_struct(bad_file).is_err(),
                "entry {bad:?} must be rejected"
            );
        }

        // Duplicate signer ids are rejected.
        let dup = ServerConfigFile {
            trusted_radon_keys: vec![entry.clone(), entry],
            ..Default::default()
        };
        assert!(
            ServerConfig::from_file_struct(dup)
                .unwrap_err()
                .contains("duplicate")
        );
    }

    #[test]
    fn simulation_profile_defaults_roundtrips_and_validates() {
        // Default (and omitted legacy value) is balanced.
        assert_eq!(
            ServerConfigFile::default().simulation_profile,
            SimulationProfile::Balanced
        );
        let legacy: ServerConfigFile = toml::from_str("motd = \"x\"\n").unwrap();
        assert_eq!(legacy.simulation_profile, SimulationProfile::Balanced);
        let cfg = ServerConfig::from_file_struct(ServerConfigFile::default()).unwrap();
        assert_eq!(cfg.simulation_profile, SimulationProfile::Balanced);
        assert_eq!(cfg.simulation_rules(), SimulationRules::default());
        assert!(cfg.simulation_rules().overload_tick_cap_ms > 0);
        assert!(!cfg.simulation_rules().headless_piston_exploit);
        assert!(!cfg.simulation_rules().fire_spread_enabled);

        // TOML roundtrip through the [gameplay] section + rejection.
        let vanilla = ServerConfigFile {
            simulation_profile: SimulationProfile::Vanilla,
            ..Default::default()
        };
        let toml_text = write_server_toml(&vanilla);
        assert!(toml_text.contains("simulation_profile = \"vanilla\""));
        let parsed = parse_server_toml(&toml_text).unwrap();
        assert_eq!(parsed.simulation_profile, SimulationProfile::Vanilla);
        let rules = ServerConfig::from_file_struct(parsed)
            .unwrap()
            .simulation_rules();
        assert_eq!(
            rules,
            SimulationRules::for_profile(SimulationProfile::Vanilla)
        );
        assert_eq!(rules.overload_tick_cap_ms, 0);
        assert!(rules.headless_piston_exploit);
        assert!(rules.fire_spread_enabled);
        assert!(rules.fluid_interactions_full);
        assert!(parse_server_toml("simulation_profile = \"bogus\"\n").is_err());

        // Properties roundtrip (main file, Gameplay section) + rejection.
        let props = write_properties(&vanilla).unwrap();
        assert!(props.contains("simulation-profile=vanilla"), "{props}");
        assert_eq!(
            read_properties(&props).unwrap().simulation_profile,
            SimulationProfile::Vanilla
        );
        assert_eq!(
            read_properties("simulation_profile=balanced\n")
                .unwrap()
                .simulation_profile,
            SimulationProfile::Balanced
        );
        assert!(read_properties("simulation-profile=bogus\n").is_err());
        assert_eq!(
            SimulationProfile::parse(" Vanilla ").unwrap(),
            SimulationProfile::Vanilla
        );
        assert!(SimulationProfile::parse("fast").is_err());
    }
}
