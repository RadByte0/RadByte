//! Modular reconnect engine for backend restarts.
//!
//! Two modes, selected by `reconnect_mode` in `proxy.toml`:
//!
//! * [`crate::config::ReconnectMode::Seamless`] (default): Silent
//!   Configuration Replay ([`silent`]) — the player never leaves
//!   `Play`, sees no `StartConfiguration`, and stale tab/bossbar UI is
//!   cleaned up ([`ui_tracker`]). Any registry/pack/mod change, unknown
//!   challenge, or backend error silently falls back to fast-reconfigure.
//! * [`crate::config::ReconnectMode::FastReconfigure`]: always the
//!   standard `StartConfiguration`, accelerated by running the client
//!   handshake and backend login in parallel ([`fast_reconfig`]).
//!
//! With `FastReconfigure` no transcript/UI state is allocated at all.

pub(crate) mod fast_reconfig;
pub(crate) mod protocol_ids;
pub(crate) mod silent;
pub(crate) mod transcript;
pub(crate) mod ui_tracker;

use std::net::SocketAddr;

use bytes::BytesMut;
use rad_core::codec::CompressionConfig;
use rad_core::packet::handshake::Handshake;
use tokio::net::TcpStream;
use tracing::debug;

use crate::config::{ProxyConfig, ReconnectMode};
use crate::metrics::ProxyMetrics;
use crate::net::stream::EncryptedStream;

use super::PlayerIdentity;
use protocol_ids::ProtocolReconnectIds;
use silent::{SilentFallbackReason, SilentReconnectResult, try_silent_reconnect};
use transcript::ConfigTranscript;
use ui_tracker::PlayUiTracker;

/// Result of [`execute_reconnect`]: where the session continues.
pub enum ReconnectOutcome {
    /// Silent replay succeeded: client and backend are both in `Play`.
    Play {
        backend: TcpStream,
        backend_compression: Option<CompressionConfig>,
        backend_buf: BytesMut,
    },
    /// Fast-reconfigure succeeded: both sides are in `Configuration`.
    Configuration {
        backend: TcpStream,
        backend_compression: Option<CompressionConfig>,
        backend_buf: BytesMut,
    },
    /// The client went away (or both reconnect branches failed).
    ClientClosed,
}

/// Reconnects a held player to `target_addr` after a backend restart.
///
/// Tries Silent Configuration Replay first when the mode and transcript
/// allow it; on any fallback reason it transparently continues with
/// the accelerated `StartConfiguration` path over a fresh connection.
/// The player is never kicked by this function.
#[allow(clippy::too_many_arguments)]
pub async fn execute_reconnect(
    client: &mut EncryptedStream,
    client_buf: &mut BytesMut,
    client_compression: Option<CompressionConfig>,
    backend_stream: Option<TcpStream>,
    target_addr: SocketAddr,
    handshake: &Handshake,
    peer_addr: SocketAddr,
    identity: &PlayerIdentity,
    cfg: &ProxyConfig,
    legacy_protocol: bool,
    protocol: i32,
    transcript: Option<&ConfigTranscript>,
    ui_tracker: &mut PlayUiTracker,
    metrics: &ProxyMetrics,
) -> ReconnectOutcome {
    let silent_eligible = cfg.reconnect_mode == ReconnectMode::Seamless
        && ProtocolReconnectIds::for_version(protocol).is_some()
        && !ui_tracker.overflow
        && transcript.is_some_and(|t| {
            t.backend_addr == target_addr && !t.replay_unavailable && t.protocol == protocol
        });

    let mut backend_stream = backend_stream;
    if silent_eligible {
        let transcript = transcript.expect("eligibility checked above");
        match try_silent_reconnect(
            client,
            client_buf,
            client_compression,
            backend_stream.take(),
            target_addr,
            handshake,
            peer_addr,
            identity,
            cfg,
            legacy_protocol,
            protocol,
            transcript,
            ui_tracker,
        )
        .await
        {
            SilentReconnectResult::ReadyForPlay {
                backend,
                backend_compression,
                backend_buf,
            } => {
                metrics.record_reconnect_seamless_ok();
                return ReconnectOutcome::Play {
                    backend,
                    backend_compression,
                    backend_buf,
                };
            }
            SilentReconnectResult::ClientClosed => return ReconnectOutcome::ClientClosed,
            SilentReconnectResult::Fallback(reason) => {
                match reason {
                    SilentFallbackReason::HashMismatch => {
                        metrics.record_reconnect_seamless_fallback_hash()
                    }
                    SilentFallbackReason::UnknownChallenge | SilentFallbackReason::BackendError => {
                        metrics.record_reconnect_seamless_fallback_challenge()
                    }
                }
                debug!(?reason, %target_addr, "silent reconnect fell back to fast_reconfigure");
                // Fall through with a fresh backend connection.
            }
        }
    }

    match fast_reconfig::parallel_switch_to_backend(
        client,
        client_buf,
        client_compression,
        backend_stream,
        target_addr,
        handshake,
        peer_addr,
        identity,
        cfg,
        legacy_protocol,
        protocol,
    )
    .await
    {
        Some((backend, backend_compression, backend_buf)) => {
            metrics.record_reconnect_fast_reconfig_ok();
            ui_tracker.reset();
            ReconnectOutcome::Configuration {
                backend,
                backend_compression,
                backend_buf,
            }
        }
        None => ReconnectOutcome::ClientClosed,
    }
}
