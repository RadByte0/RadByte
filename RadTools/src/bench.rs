//! `bench loadbot` command: headless bot load harness against a RadByte server.
//!
//! Connects N bots via `rad_core::client::HeadlessClient` (offline-mode
//! handshake/login/configuration into Play), then either idles answering
//! keepalives or walks with small deterministic movement packets. Reports
//! join latency/ramp, bot-observed inter-keepalive gaps (labelled proxy,
//! never server MSPT), packet/chunk counts, disconnect/reconnect continuity
//! for proxy-restart windows, and RSS where the platform exposes it without
//! extra dependencies (Linux `/proc/<pid>/status` `VmRSS`; elsewhere `n/a`).

use std::ffi::OsString;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rad_core::client::{ClientConfig, ClientError, HeadlessClient};
use rad_core::packet::Packet as _;
use rad_core::packet::play::{LevelChunkWithLight, MovePlayerPosRot, SynchronizePlayerPosition};

/// Default bot count when `--bots` is omitted.
pub const DEFAULT_BOTS: usize = 100;
/// Default run duration (seconds) when `--duration` is omitted.
pub const DEFAULT_DURATION_SECS: u64 = 30;
/// Upper bound accepted for `--bots` (matches the server login cap default).
pub const MAX_BOTS: usize = 1024;
/// Poll interval while `--measure-start` waits for status readiness.
const START_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Delay between reconnect attempts under `--proxy-restart-hint`.
const RECONNECT_BACKOFF: Duration = Duration::from_millis(500);
/// Interval between deterministic walk steps per bot.
const WALK_INTERVAL: Duration = Duration::from_millis(250);

const USAGE: &str = "Usage: rad-tools bench loadbot --target <host:port> [--bots N] [--duration secs] [--mode idle|walk] [--measure-start] [--start-timeout-secs secs] [--server-pid pid] [--out file.json] [--username-prefix LB] [--proxy-restart-hint]";

/// Bot behaviour after joining Play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadbotMode {
    /// Answer keepalives/teleport confirms only; send nothing.
    Idle,
    /// Idle plus small deterministic `MovePlayerPosRot` steps around spawn.
    Walk,
}

impl LoadbotMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Walk => "walk",
        }
    }
}

/// Parsed `bench loadbot` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadbotArgs {
    /// `host:port` target as supplied by the user.
    pub target: String,
    /// Resolved socket address.
    pub addr: SocketAddr,
    /// Host part sent in the handshake.
    pub host: String,
    /// Port part sent in the handshake.
    pub port: u16,
    /// Number of bots to attempt.
    pub bots: usize,
    /// Seconds from launch until bots stop (join time included).
    pub duration_secs: u64,
    /// Bot behaviour after joining.
    pub mode: LoadbotMode,
    /// Poll status-ping until ready and report elapsed time first.
    pub measure_start: bool,
    /// Cap for `--measure-start` polling.
    pub start_timeout_secs: u64,
    /// Optional server PID for RSS sampling.
    pub server_pid: Option<u32>,
    /// Optional JSON output file (JSON goes to stdout when omitted).
    pub out: Option<PathBuf>,
    /// Username prefix; bot `i` logs in as `<prefix><i:04>`.
    pub username_prefix: String,
    /// Reconnect fresh logins after drops and count continuity events.
    pub proxy_restart_hint: bool,
}

fn parse_u<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T, String>
where
    T::Err: std::fmt::Display,
{
    value
        .parse::<T>()
        .map_err(|e| format!("invalid value for {flag}: '{value}': {e}"))
}

/// Splits `--flag=value` / `--flag value` forms.
fn next_value<'a>(
    flag: &str,
    inline: Option<&'a str>,
    iter: &mut impl Iterator<Item = &'a OsString>,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value.to_owned());
    }
    let value = iter
        .next()
        .and_then(|v| v.to_str())
        .ok_or_else(|| format!("missing value for {flag}"))?;
    Ok(value.to_owned())
}

impl LoadbotArgs {
    /// Parses `bench loadbot` flags (both `--flag value` and `--flag=value`).
    pub fn parse(args: &[OsString]) -> Result<Self, String> {
        let mut target: Option<String> = None;
        let mut bots = DEFAULT_BOTS;
        let mut duration_secs = DEFAULT_DURATION_SECS;
        let mut mode = LoadbotMode::Idle;
        let mut measure_start = false;
        let mut start_timeout_secs: u64 = 120;
        let mut server_pid: Option<u32> = None;
        let mut out: Option<PathBuf> = None;
        let mut username_prefix = "LB".to_owned();
        let mut proxy_restart_hint = false;

        let mut iter = args.iter();
        while let Some(raw) = iter.next() {
            let flag_os = raw;
            let flag_str = flag_os.to_str().ok_or("flag must be UTF-8")?;
            let (flag, inline) = match flag_str.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (flag_str, None),
            };
            match flag {
                "--target" => target = Some(next_value(flag, inline, &mut iter)?),
                "--bots" => bots = parse_u(flag, &next_value(flag, inline, &mut iter)?)?,
                "--duration" => {
                    duration_secs = parse_u(flag, &next_value(flag, inline, &mut iter)?)?;
                }
                "--mode" => {
                    let value = next_value(flag, inline, &mut iter)?;
                    mode = match value.as_str() {
                        "idle" => LoadbotMode::Idle,
                        "walk" => LoadbotMode::Walk,
                        other => {
                            return Err(format!("invalid --mode '{other}': expected idle|walk"));
                        }
                    };
                }
                "--measure-start" => {
                    if inline.is_some() {
                        return Err("--measure-start takes no value".to_owned());
                    }
                    measure_start = true;
                }
                "--start-timeout-secs" => {
                    start_timeout_secs = parse_u(flag, &next_value(flag, inline, &mut iter)?)?;
                }
                "--server-pid" => {
                    server_pid = Some(parse_u(flag, &next_value(flag, inline, &mut iter)?)?);
                }
                "--out" => out = Some(PathBuf::from(next_value(flag, inline, &mut iter)?)),
                "--username-prefix" => {
                    username_prefix = next_value(flag, inline, &mut iter)?;
                }
                "--proxy-restart-hint" => {
                    if inline.is_some() {
                        return Err("--proxy-restart-hint takes no value".to_owned());
                    }
                    proxy_restart_hint = true;
                }
                other => return Err(format!("unknown flag {other:?}\n{USAGE}")),
            }
        }

        let target = target.ok_or_else(|| format!("--target is required\n{USAGE}"))?;
        if !(1..=MAX_BOTS).contains(&bots) {
            return Err(format!("--bots must be in 1..={MAX_BOTS}, got {bots}"));
        }
        if duration_secs == 0 {
            return Err("--duration must be at least 1 second".to_owned());
        }
        if start_timeout_secs == 0 {
            return Err("--start-timeout-secs must be at least 1 second".to_owned());
        }
        if username_prefix.is_empty()
            || username_prefix.len() > 12
            || !username_prefix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(
                "--username-prefix must be 1..=12 ASCII alphanumeric/underscore".to_owned(),
            );
        }

        let (host, port, addr) = resolve_target(&target)?;
        Ok(Self {
            target,
            addr,
            host,
            port,
            bots,
            duration_secs,
            mode,
            measure_start,
            start_timeout_secs,
            server_pid,
            out,
            username_prefix,
            proxy_restart_hint,
        })
    }
}

fn resolve_target(target: &str) -> Result<(String, u16, SocketAddr), String> {
    if let Ok(addr) = target.parse::<SocketAddr>() {
        return Ok((addr.ip().to_string(), addr.port(), addr));
    }
    let mut addrs = target
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve --target '{target}': {e}"))?;
    let addr = addrs
        .next()
        .ok_or_else(|| format!("cannot resolve --target '{target}': no addresses"))?;
    let host = target.rsplit_once(':').map_or_else(
        || target.to_owned(),
        |(h, _)| h.trim_matches(['[', ']']).to_owned(),
    );
    Ok((host, addr.port(), addr))
}

/// Outcome kind for a bot (or its final failure), frozen taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeKind {
    /// Joined and stayed (or recovered under `--proxy-restart-hint`) to deadline.
    Ok,
    /// Never reached Play.
    FailedConnect,
    /// Play disconnect packet / server kick.
    FailedDisconnected,
    /// Peer closed the connection (`UnexpectedEof`).
    FailedEof,
    /// Server requested online-mode encryption.
    FailedEncryption,
    /// Protocol decode/framing error.
    FailedProtocol,
    /// Other I/O error (reset, broken pipe, ...).
    FailedIo,
}

impl OutcomeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::FailedConnect => "failed_connect",
            Self::FailedDisconnected => "failed_disconnected",
            Self::FailedEof => "failed_eof",
            Self::FailedEncryption => "failed_encryption",
            Self::FailedProtocol => "failed_protocol",
            Self::FailedIo => "failed_io",
        }
    }
}

/// Classifies a client error into the frozen outcome taxonomy.
#[must_use]
pub fn classify_client_error(error: &ClientError) -> OutcomeKind {
    match error {
        ClientError::Io(_) => OutcomeKind::FailedIo,
        ClientError::Protocol(_) => OutcomeKind::FailedProtocol,
        ClientError::UnexpectedEof => OutcomeKind::FailedEof,
        ClientError::Disconnected(_) => OutcomeKind::FailedDisconnected,
        ClientError::EncryptionRequired => OutcomeKind::FailedEncryption,
    }
}

fn is_idle_timeout(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Io(e)
            if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
    )
}

/// Nearest-rank percentile over millisecond samples (`None` when empty).
#[must_use]
pub fn percentile_ms(samples_ms: &[f64], percentile: f64) -> Option<f64> {
    if samples_ms.is_empty() {
        return None;
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pct = percentile.clamp(0.0, 100.0);
    let rank = ((pct / 100.0) * sorted.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    Some(sorted[idx])
}

/// Percentile summary over millisecond samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SummaryMs {
    /// Number of samples.
    pub samples: usize,
    /// Mean.
    pub mean_ms: Option<f64>,
    /// p50 (nearest-rank).
    pub p50_ms: Option<f64>,
    /// p95 (nearest-rank).
    pub p95_ms: Option<f64>,
    /// p99 (nearest-rank).
    pub p99_ms: Option<f64>,
    /// Maximum.
    pub max_ms: Option<f64>,
}

/// Summarizes millisecond samples (nearest-rank percentiles).
#[must_use]
pub fn summarize_ms(samples_ms: &[f64]) -> SummaryMs {
    SummaryMs {
        samples: samples_ms.len(),
        mean_ms: if samples_ms.is_empty() {
            None
        } else {
            Some(samples_ms.iter().sum::<f64>() / samples_ms.len() as f64)
        },
        p50_ms: percentile_ms(samples_ms, 50.0),
        p95_ms: percentile_ms(samples_ms, 95.0),
        p99_ms: percentile_ms(samples_ms, 99.0),
        max_ms: samples_ms.iter().copied().reduce(f64::max),
    }
}

/// Deterministic walk offset for `step`: 8-step square loop, radius 0.5 blocks.
/// Returns `(dx, dz, yaw_degrees)`.
#[must_use]
pub fn walk_offset(step: u64) -> (f64, f64, f32) {
    const SQUARE: [(f64, f64); 8] = [
        (0.5, 0.0),
        (0.5, 0.5),
        (0.0, 0.5),
        (-0.5, 0.5),
        (-0.5, 0.0),
        (-0.5, -0.5),
        (0.0, -0.5),
        (0.5, -0.5),
    ];
    let phase = (step % 8) as usize;
    let (dx, dz) = SQUARE[phase];
    (dx, dz, phase as f32 * 45.0)
}

/// Parses `VmRSS:` (KiB) out of `/proc/<pid>/status` content.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[must_use]
pub fn parse_vm_rss_bytes(status: &str) -> Option<u64> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kib.saturating_mul(1024));
        }
    }
    None
}

/// RSS of `pid` in bytes where the platform exposes it without new deps.
/// Linux: `/proc/<pid>/status`. Other platforms: `None` (`RSS n/a`) —
/// `windows-sys` is not a RadTools dependency, so Windows reports honestly
/// unavailable instead of inventing a number.
#[must_use]
pub fn read_rss_bytes_pid(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        parse_vm_rss_bytes(&raw)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// RSS of this (bot) process in bytes; `None` where unsupported.
#[must_use]
pub fn self_rss_bytes() -> Option<u64> {
    read_rss_bytes_pid(std::process::id())
}

/// Platform note explaining RSS availability, always truthful.
#[must_use]
pub fn rss_note() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        "Linux /proc/<pid>/status VmRSS"
    }
    #[cfg(not(target_os = "linux"))]
    {
        "RSS n/a on this platform (windows-sys is not a RadTools dependency; \
         no /proc on this OS)"
    }
}

#[derive(Debug, Clone)]
struct BotRecord {
    index: usize,
    username: String,
    joined: bool,
    join_latency_ms: Option<f64>,
    join_start_offset_ms: f64,
    join_end_offset_ms: Option<f64>,
    outcome: OutcomeKind,
    detail: Option<String>,
    keepalive_gaps_ms: Vec<f64>,
    packets_received: u64,
    chunks_received: u64,
    keepalives_answered: u64,
    position_syncs: u64,
    moves_sent: u64,
    disconnects: u64,
    reconnects: u64,
}

impl BotRecord {
    fn new(index: usize, username: String, start_offset: Duration) -> Self {
        Self {
            index,
            username,
            joined: false,
            join_latency_ms: None,
            join_start_offset_ms: duration_ms(start_offset),
            join_end_offset_ms: None,
            outcome: OutcomeKind::FailedConnect,
            detail: None,
            keepalive_gaps_ms: Vec::new(),
            packets_received: 0,
            chunks_received: 0,
            keepalives_answered: 0,
            position_syncs: 0,
            moves_sent: 0,
            disconnects: 0,
            reconnects: 0,
        }
    }
}

fn duration_ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn bot_client_config() -> ClientConfig {
    ClientConfig {
        connect_timeout: Duration::from_secs(10),
        // Client-default 5 s: a shorter timeout aborts logins under join
        // storms (server needs >1 s/packet at 100 simultaneous joins).
        // The idle/walk loop still ticks on every received packet, and
        // partial frames stay buffered in the session between polls.
        io_timeout: Duration::from_secs(5),
        ..ClientConfig::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn run_bot(
    index: usize,
    username: String,
    addr: SocketAddr,
    host: String,
    port: u16,
    mode: LoadbotMode,
    proxy_restart_hint: bool,
    run_start: Instant,
    deadline: Instant,
) -> BotRecord {
    let mut record = BotRecord::new(index, username.clone(), run_start.elapsed());
    let cfg = bot_client_config();
    let mut base_pos: Option<(f64, f64, f64)>;
    let mut walk_step: u64 = 0;
    let mut next_move = Instant::now();
    let mut last_error: Option<OutcomeKind> = None;
    let mut last_detail: Option<String> = None;
    let mut connected_at_end = false;

    'sessions: loop {
        if Instant::now() >= deadline {
            break;
        }
        let join_started = Instant::now();
        let mut session = match HeadlessClient::connect_play(addr, &host, port, &username, &cfg) {
            Ok(session) => session,
            Err(error) => {
                last_error = Some(classify_client_error(&error));
                last_detail = Some(error.to_string());
                if proxy_restart_hint && Instant::now() < deadline {
                    std::thread::sleep(RECONNECT_BACKOFF);
                    continue 'sessions;
                }
                break 'sessions;
            }
        };
        let joined_at = Instant::now();
        if !record.joined {
            record.joined = true;
            record.join_latency_ms = Some(duration_ms(joined_at.duration_since(join_started)));
            record.join_end_offset_ms = Some(duration_ms(run_start.elapsed()));
        } else {
            record.reconnects += 1;
        }
        // Fresh position base per (re)login until the server syncs us again.
        base_pos = None;
        let mut last_keepalive: Option<Instant> = None;

        while Instant::now() < deadline {
            match session.poll_event() {
                Ok(None) => {
                    // poll_event returns None only for an answered keepalive.
                    let now = Instant::now();
                    if let Some(prev) = last_keepalive {
                        record
                            .keepalive_gaps_ms
                            .push(duration_ms(now.duration_since(prev)));
                    }
                    last_keepalive = Some(now);
                    record.keepalives_answered += 1;
                }
                Ok(Some(raw)) => {
                    record.packets_received += 1;
                    if raw.id == LevelChunkWithLight::ID {
                        record.chunks_received += 1;
                    }
                    if raw.id == SynchronizePlayerPosition::ID
                        && let Ok(sync) = raw.decode_as::<SynchronizePlayerPosition>()
                    {
                        base_pos = Some((sync.x, sync.y, sync.z));
                        record.position_syncs += 1;
                    }
                }
                Err(error) if is_idle_timeout(&error) => {}
                Err(error) => {
                    last_error = Some(classify_client_error(&error));
                    last_detail = Some(error.to_string());
                    record.disconnects += 1;
                    break;
                }
            }
            if mode == LoadbotMode::Walk
                && let Some((bx, by, bz)) = base_pos
            {
                let now = Instant::now();
                if now >= next_move {
                    let (dx, dz, yaw) = walk_offset(walk_step);
                    walk_step = walk_step.wrapping_add(1);
                    let packet = MovePlayerPosRot {
                        x: bx + dx,
                        y: by,
                        z: bz + dz,
                        yaw,
                        pitch: 0.0,
                        flags: 1, // on_ground
                    };
                    match session.send_packet(&packet) {
                        Ok(()) => record.moves_sent += 1,
                        Err(error) => {
                            last_error = Some(classify_client_error(&error));
                            last_detail = Some(error.to_string());
                            record.disconnects += 1;
                            break;
                        }
                    }
                    next_move = now + WALK_INTERVAL;
                }
            }
        }

        if Instant::now() >= deadline {
            connected_at_end = true;
            break 'sessions;
        }
        // Dropped before deadline.
        if proxy_restart_hint {
            std::thread::sleep(RECONNECT_BACKOFF);
            continue 'sessions;
        }
        break 'sessions;
    }

    record.outcome = if !record.joined {
        last_error.unwrap_or(OutcomeKind::FailedConnect)
    } else if connected_at_end {
        // Stayed to deadline, or recovered after drops (hint mode).
        OutcomeKind::Ok
    } else {
        // Joined, then dropped with no successful recovery (or no hint).
        last_error.unwrap_or(OutcomeKind::FailedDisconnected)
    };
    record.detail = last_detail;
    record
}

/// Polls status-ping until success or timeout. Returns
/// `(success, elapsed_to_first_success, attempts, last_error)`.
fn measure_start(
    addr: SocketAddr,
    host: &str,
    port: u16,
    timeout: Duration,
) -> (bool, Option<Duration>, usize, Option<String>) {
    let started = Instant::now();
    let mut attempts = 0usize;
    loop {
        attempts += 1;
        let remaining = timeout.saturating_sub(started.elapsed());
        let cfg = ClientConfig {
            connect_timeout: remaining.min(Duration::from_secs(2)),
            io_timeout: remaining.min(Duration::from_secs(2)),
            ..ClientConfig::default()
        };
        match HeadlessClient::fetch_status(addr, host, port, &cfg) {
            Ok(_) => return (true, Some(started.elapsed()), attempts, None),
            Err(error) => {
                if started.elapsed() >= timeout {
                    return (false, None, attempts, Some(error.to_string()));
                }
            }
        }
        std::thread::sleep(START_POLL_INTERVAL);
    }
}

/// Aggregated run metrics, ready for JSON + human rendering.
#[derive(Debug, Clone)]
pub struct LoadbotReport {
    /// Full JSON report value.
    pub json: serde_json::Value,
    /// Bots that reached Play.
    pub connected: usize,
    /// Bots requested.
    pub requested: usize,
}

fn summary_json(summary: &SummaryMs) -> serde_json::Value {
    serde_json::json!({
        "samples": summary.samples,
        "mean_ms": summary.mean_ms,
        "p50_ms": summary.p50_ms,
        "p95_ms": summary.p95_ms,
        "p99_ms": summary.p99_ms,
        "max_ms": summary.max_ms,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    args: &LoadbotArgs,
    records: &[BotRecord],
    start_measurement: Option<(bool, Option<Duration>, usize, Option<String>)>,
    server_rss_samples: &[u64],
    bot_rss: Option<u64>,
    measured_elapsed: Duration,
) -> LoadbotReport {
    let requested = args.bots;
    let connected = records.iter().filter(|r| r.joined).count();
    let mut ok = 0usize;
    let mut by_kind = serde_json::Map::new();
    for record in records {
        if record.outcome == OutcomeKind::Ok {
            ok += 1;
        }
        let key = record.outcome.as_str();
        let entry = by_kind
            .entry(key.to_owned())
            .or_insert_with(|| serde_json::json!(0));
        *entry = serde_json::json!(entry.as_u64().unwrap_or(0) + 1);
    }
    let failed = requested.saturating_sub(ok);

    let join_samples: Vec<f64> = records.iter().filter_map(|r| r.join_latency_ms).collect();
    let join_summary = summarize_ms(&join_samples);
    let ramp_ms = match (
        records
            .iter()
            .map(|r| r.join_start_offset_ms)
            .reduce(f64::min),
        records
            .iter()
            .filter_map(|r| r.join_end_offset_ms)
            .reduce(f64::max),
    ) {
        (Some(first), Some(last)) => Some(last - first),
        _ => None,
    };

    let gaps: Vec<f64> = records
        .iter()
        .flat_map(|r| r.keepalive_gaps_ms.iter().copied())
        .collect();
    let gap_summary = summarize_ms(&gaps);

    let server_rss_json = match args.server_pid {
        Some(pid) => serde_json::json!({
            "pid": pid,
            "samples_bytes": server_rss_samples,
            "sample_count": server_rss_samples.len(),
            "min_bytes": server_rss_samples.iter().min(),
            "max_bytes": server_rss_samples.iter().max(),
            "last_bytes": server_rss_samples.last(),
            "note": rss_note(),
        }),
        None => serde_json::Value::Null,
    };

    let start_json = start_measurement.as_ref().map_or_else(
        || serde_json::json!({"attempted": false}),
        |(success, elapsed, attempts, error)| {
            serde_json::json!({
                "attempted": true,
                "success": success,
                "elapsed_ms": elapsed.map(duration_ms),
                "attempts": attempts,
                "error": error,
            })
        },
    );

    let outcome = if connected > 0 && failed == 0 {
        "ok"
    } else {
        "failed"
    };

    let json = serde_json::json!({
        "schema": "rad-tools.loadbot/v1",
        "tool_version": env!("CARGO_PKG_VERSION"),
        "unix_time_secs": SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        "target": args.target,
        "mode": args.mode.as_str(),
        "outcome": outcome,
        "bots_are_not_players": true,
        "caveat": "Headless bots are not players: no rendering, no input devices, \
                   no real-client chunk streaming behaviour. Compare only \
                   behaviour-matched profiles on identical bots (spec R-B1/R-B3).",
        "requested": {
            "bots": requested,
            "duration_secs": args.duration_secs,
            "mode": args.mode.as_str(),
            "proxy_restart_hint": args.proxy_restart_hint,
            "username_prefix": args.username_prefix,
        },
        "measured_elapsed_ms": duration_ms(measured_elapsed),
        "measure_start": start_json,
        "bots": {
            "attempted": records.len(),
            "connected": connected,
            "connected_pct": if requested == 0 {
                0.0
            } else {
                connected as f64 * 100.0 / requested as f64
            },
            "ok": ok,
            "failed": failed,
            "outcomes_by_kind": by_kind,
        },
        "join": {
            "ramp_ms": ramp_ms,
            "latency": summary_json(&join_summary),
        },
        "bot_observed_keepalive_gaps": {
            "label": "MSPT proxy: inter-keepalive gaps observed by bots \
                      (time between successive keepalive packets as received \
                      by each bot). This is NOT server MSPT.",
            "interval": summary_json(&gap_summary),
        },
        "packets": {
            "received_total": records.iter().map(|r| r.packets_received).sum::<u64>(),
            "chunks_received": records.iter().map(|r| r.chunks_received).sum::<u64>(),
            "keepalives_answered": records.iter().map(|r| r.keepalives_answered).sum::<u64>(),
            "position_syncs": records.iter().map(|r| r.position_syncs).sum::<u64>(),
            "moves_sent": records.iter().map(|r| r.moves_sent).sum::<u64>(),
        },
        "continuity": {
            "proxy_restart_hint": args.proxy_restart_hint,
            "disconnects_observed": records.iter().map(|r| r.disconnects).sum::<u64>(),
            "reconnects": records.iter().map(|r| r.reconnects).sum::<u64>(),
            "note": "With --proxy-restart-hint, dropped bots retry a fresh \
                     login after a short backoff; seamless proxy continuity \
                     itself is covered by rad-proxy tests, here we only \
                     measure bot-observed continuity.",
        },
        "bot_process_rss_bytes": bot_rss,
        "bot_process_rss_note": rss_note(),
        "server_rss": server_rss_json,
        "bot_records": records
            .iter()
            .map(|r| {
                serde_json::json!({
                    "index": r.index,
                    "username": r.username,
                    "joined": r.joined,
                    "join_latency_ms": r.join_latency_ms,
                    "outcome": r.outcome.as_str(),
                    "detail": r.detail,
                    "keepalives_answered": r.keepalives_answered,
                    "chunks_received": r.chunks_received,
                    "moves_sent": r.moves_sent,
                    "disconnects": r.disconnects,
                    "reconnects": r.reconnects,
                })
            })
            .collect::<Vec<_>>(),
    });

    LoadbotReport {
        json,
        connected,
        requested,
    }
}

fn fmt_opt_ms(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1} ms"))
}

/// Human-readable summary of a report built by [`build_report`].
#[must_use]
pub fn human_summary(report: &LoadbotReport) -> String {
    let j = &report.json;
    let bots = &j["bots"];
    let join = &j["join"]["latency"];
    let gaps = &j["bot_observed_keepalive_gaps"]["interval"];
    let packets = &j["packets"];
    let continuity = &j["continuity"];
    let get_f = |v: &serde_json::Value| v.as_f64();
    format!(
        "loadbot target={} mode={} outcome={}\n\
         bots: {}/{} connected ({:.1}%), ok={} failed={}\n\
         join ramp: {} | latency p50={} p95={} p99={} max={} (n={})\n\
         bot-observed inter-keepalive gaps (MSPT proxy, NOT server MSPT): \
         p50={} p95={} p99={} max={} (n={})\n\
         packets: received={} chunks={} keepalives_answered={} moves_sent={}\n\
         continuity: disconnects={} reconnects={} (proxy_restart_hint={})\n\
         bot-process RSS: {} bytes ({})\n\
         server RSS: {}\n\
         measure-start: {}\n\
         caveat: bots are not players",
        j["target"],
        j["mode"],
        j["outcome"],
        bots["connected"],
        report.requested,
        bots["connected_pct"].as_f64().unwrap_or(0.0),
        bots["ok"],
        bots["failed"],
        fmt_opt_ms(get_f(&j["join"]["ramp_ms"])),
        fmt_opt_ms(get_f(&join["p50_ms"])),
        fmt_opt_ms(get_f(&join["p95_ms"])),
        fmt_opt_ms(get_f(&join["p99_ms"])),
        fmt_opt_ms(get_f(&join["max_ms"])),
        join["samples"],
        fmt_opt_ms(get_f(&gaps["p50_ms"])),
        fmt_opt_ms(get_f(&gaps["p95_ms"])),
        fmt_opt_ms(get_f(&gaps["p99_ms"])),
        fmt_opt_ms(get_f(&gaps["max_ms"])),
        gaps["samples"],
        packets["received_total"],
        packets["chunks_received"],
        packets["keepalives_answered"],
        packets["moves_sent"],
        continuity["disconnects_observed"],
        continuity["reconnects"],
        continuity["proxy_restart_hint"],
        j["bot_process_rss_bytes"],
        j["bot_process_rss_note"],
        if j["server_rss"].is_null() {
            "not requested".to_owned()
        } else {
            format!(
                "pid={} samples={} last={} bytes ({})",
                j["server_rss"]["pid"],
                j["server_rss"]["sample_count"],
                j["server_rss"]["last_bytes"],
                j["server_rss"]["note"],
            )
        },
        j["measure_start"],
    )
}

/// Runs a loadbot scenario end to end and returns the aggregated report.
pub fn run_loadbot(args: &LoadbotArgs) -> LoadbotReport {
    let run_start = Instant::now();

    let start_measurement = if args.measure_start {
        Some(measure_start(
            args.addr,
            &args.host,
            args.port,
            Duration::from_secs(args.start_timeout_secs),
        ))
    } else {
        None
    };

    // Optional server-RSS sampler thread (2 s cadence).
    let sampler_stop = Arc::new(AtomicBool::new(false));
    let sampler_samples: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let sampler_handle = args.server_pid.map(|pid| {
        let stop = Arc::clone(&sampler_stop);
        let samples = Arc::clone(&sampler_samples);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Some(bytes) = read_rss_bytes_pid(pid)
                    && let Ok(mut guard) = samples.lock()
                {
                    guard.push(bytes);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
    });

    let deadline = Instant::now() + Duration::from_secs(args.duration_secs);
    let mut handles = Vec::with_capacity(args.bots);
    for index in 0..args.bots {
        let username = format!("{}{index:04}", args.username_prefix);
        // Username cap: prefix(<=12) + 4 digits could exceed 16 chars; truncate.
        let username: String = username.chars().take(16).collect();
        let addr = args.addr;
        let host = args.host.clone();
        let port = args.port;
        let mode = args.mode;
        let hint = args.proxy_restart_hint;
        let t0 = run_start;
        handles.push(std::thread::spawn(move || {
            run_bot(index, username, addr, host, port, mode, hint, t0, deadline)
        }));
    }
    let mut records = Vec::with_capacity(handles.len());
    for handle in handles {
        match handle.join() {
            Ok(record) => records.push(record),
            Err(_) => records.push(BotRecord {
                index: records.len(),
                username: String::new(),
                joined: false,
                join_latency_ms: None,
                join_start_offset_ms: 0.0,
                join_end_offset_ms: None,
                outcome: OutcomeKind::FailedIo,
                detail: Some("bot thread panicked".to_owned()),
                keepalive_gaps_ms: Vec::new(),
                packets_received: 0,
                chunks_received: 0,
                keepalives_answered: 0,
                position_syncs: 0,
                moves_sent: 0,
                disconnects: 0,
                reconnects: 0,
            }),
        }
    }

    sampler_stop.store(true, Ordering::Relaxed);
    if let Some(handle) = sampler_handle {
        let _ = handle.join();
    }
    let server_rss_samples = sampler_samples
        .lock()
        .map_or_else(|_| Vec::new(), |g| g.clone());

    build_report(
        args,
        &records,
        start_measurement,
        &server_rss_samples,
        self_rss_bytes(),
        run_start.elapsed(),
    )
}

/// `bench loadbot` entrypoint: parses, runs, prints human summary, emits JSON
/// (file via `--out`, else stdout). Errors only when no bot connected.
pub fn command(args: &[OsString]) -> Result<(), String> {
    if args
        .iter()
        .any(|a| matches!(a.to_str(), Some("--help" | "-h")))
    {
        println!("{USAGE}");
        return Ok(());
    }
    let parsed = LoadbotArgs::parse(args)?;
    let report = run_loadbot(&parsed);
    println!("{}", human_summary(&report));

    let json_text = serde_json::to_string_pretty(&report.json)
        .map_err(|e| format!("failed to serialize report: {e}"))?;
    match &parsed.out {
        Some(path) => {
            std::fs::write(path, format!("{json_text}\n"))
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            println!("wrote JSON report to {}", path.display());
        }
        None => println!("{json_text}"),
    }

    if report.connected == 0 {
        return Err(format!(
            "no bots connected to {} (see report outcomes)",
            parsed.target
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_defaults() {
        let args = LoadbotArgs::parse(&os_args(&["--target", "127.0.0.1:25565"])).unwrap();
        assert_eq!(args.bots, DEFAULT_BOTS);
        assert_eq!(args.duration_secs, DEFAULT_DURATION_SECS);
        assert_eq!(args.mode, LoadbotMode::Idle);
        assert!(!args.measure_start);
        assert!(!args.proxy_restart_hint);
        assert_eq!(args.server_pid, None);
        assert_eq!(args.host, "127.0.0.1");
        assert_eq!(args.port, 25565);
    }

    #[test]
    fn parse_full_flags_space_and_equals_forms() {
        let args = LoadbotArgs::parse(&os_args(&[
            "--target=127.0.0.1:25566",
            "--bots",
            "10",
            "--duration=20",
            "--mode",
            "walk",
            "--measure-start",
            "--server-pid",
            "4242",
            "--out",
            "bench.json",
            "--proxy-restart-hint",
        ]))
        .unwrap();
        assert_eq!(args.bots, 10);
        assert_eq!(args.duration_secs, 20);
        assert_eq!(args.mode, LoadbotMode::Walk);
        assert!(args.measure_start);
        assert_eq!(args.server_pid, Some(4242));
        assert_eq!(args.out, Some(PathBuf::from("bench.json")));
        assert!(args.proxy_restart_hint);
        assert_eq!(args.port, 25566);
    }

    #[test]
    fn parse_rejects_bad_input() {
        for bad in [
            vec!["--bots", "5"],                                    // missing target
            vec!["--target", "127.0.0.1:25565", "--bots", "0"],     // zero bots
            vec!["--target", "127.0.0.1:25565", "--bots", "99999"], // over cap
            vec!["--target", "127.0.0.1:25565", "--mode", "fly"],   // bad mode
            vec!["--target", "127.0.0.1:25565", "--duration", "0"],
            vec!["--target", "127.0.0.1:25565", "--nope"], // unknown flag
            vec!["--target", "127.0.0.1:25565", "--bots"], // missing value
            vec!["--target", "127.0.0.1:25565", "--bots", "abc"], // non-numeric
        ] {
            assert!(
                LoadbotArgs::parse(&os_args(&bad)).is_err(),
                "expected Err for {bad:?}"
            );
        }
    }

    #[test]
    fn percentiles_nearest_rank() {
        assert_eq!(percentile_ms(&[], 95.0), None);
        let data: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile_ms(&data, 50.0), Some(50.0));
        assert_eq!(percentile_ms(&data, 95.0), Some(95.0));
        assert_eq!(percentile_ms(&data, 99.0), Some(99.0));
        assert_eq!(percentile_ms(&data, 100.0), Some(100.0));
        assert_eq!(percentile_ms(&[42.0], 95.0), Some(42.0));
        // Unsorted input is handled.
        assert_eq!(percentile_ms(&[30.0, 10.0, 20.0], 50.0), Some(20.0));
    }

    #[test]
    fn summarize_empty_and_known() {
        let empty = summarize_ms(&[]);
        assert_eq!(empty.samples, 0);
        assert_eq!(empty.p50_ms, None);
        assert_eq!(empty.max_ms, None);
        let s = summarize_ms(&[10.0, 20.0, 30.0, 40.0]);
        assert_eq!(s.samples, 4);
        assert_eq!(s.mean_ms, Some(25.0));
        assert_eq!(s.p50_ms, Some(20.0));
        assert_eq!(s.max_ms, Some(40.0));
    }

    #[test]
    fn outcome_classification() {
        assert_eq!(
            classify_client_error(&ClientError::UnexpectedEof),
            OutcomeKind::FailedEof
        );
        assert_eq!(
            classify_client_error(&ClientError::EncryptionRequired),
            OutcomeKind::FailedEncryption
        );
        assert_eq!(
            classify_client_error(&ClientError::Disconnected("kicked".to_owned())),
            OutcomeKind::FailedDisconnected
        );
        assert_eq!(
            classify_client_error(&ClientError::Io(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "refused"
            ))),
            OutcomeKind::FailedIo
        );
        assert_eq!(OutcomeKind::Ok.as_str(), "ok");
        assert_eq!(OutcomeKind::FailedConnect.as_str(), "failed_connect");
    }

    #[test]
    fn walk_offsets_are_deterministic_and_bounded() {
        for step in 0..64u64 {
            let (dx, dz, yaw) = walk_offset(step);
            assert!(
                dx.abs() <= 0.5 && dz.abs() <= 0.5,
                "step {step} out of bounds"
            );
            assert!((0.0..360.0).contains(&yaw));
        }
        assert_eq!(walk_offset(0), walk_offset(8));
        assert_eq!(walk_offset(3), (-0.5, 0.5, 135.0));
    }

    #[test]
    fn vm_rss_parsing() {
        let status = "Name:\trad-tools\nVmRSS:\t  12345 kB\nVmSize:\t 999 kB\n";
        assert_eq!(parse_vm_rss_bytes(status), Some(12345 * 1024));
        assert_eq!(parse_vm_rss_bytes("Name:\tx\n"), None);
        assert_eq!(parse_vm_rss_bytes("VmRSS:\t notanumber kB\n"), None);
    }

    #[test]
    fn report_aggregation_counts_outcomes() {
        let args = LoadbotArgs::parse(&os_args(&[
            "--target",
            "127.0.0.1:25565",
            "--bots",
            "2",
            "--duration",
            "5",
        ]))
        .unwrap();
        let mut ok_record = BotRecord::new(0, "LB0000".to_owned(), Duration::ZERO);
        ok_record.joined = true;
        ok_record.join_latency_ms = Some(12.5);
        ok_record.join_end_offset_ms = Some(30.0);
        ok_record.outcome = OutcomeKind::Ok;
        ok_record.keepalive_gaps_ms = vec![15000.0, 15010.0];
        let mut failed = BotRecord::new(1, "LB0001".to_owned(), Duration::ZERO);
        failed.outcome = OutcomeKind::FailedConnect;
        let report = build_report(
            &args,
            &[ok_record, failed],
            None,
            &[],
            None,
            Duration::from_secs(5),
        );
        assert_eq!(report.connected, 1);
        assert_eq!(report.json["bots"]["ok"], 1);
        assert_eq!(report.json["bots"]["failed"], 1);
        assert_eq!(report.json["outcome"], "failed");
        assert_eq!(report.json["join"]["latency"]["p50_ms"], 12.5);
        assert_eq!(report.json["join"]["ramp_ms"], 30.0);
        assert_eq!(
            report.json["bot_observed_keepalive_gaps"]["interval"]["samples"],
            2
        );
        let human = human_summary(&report);
        assert!(human.contains("bots are not players"));
        assert!(human.contains("NOT server MSPT"));
    }

    #[test]
    fn command_help_is_ok() {
        assert!(command(&os_args(&["--help"])).is_ok());
    }
}
