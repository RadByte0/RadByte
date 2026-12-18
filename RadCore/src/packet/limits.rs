//! Per-connection-state frame size limits and frame-length prefix validation.
//!
//! The codec enforces a single caller-supplied maximum frame size per read.
//! This module supplies the protocol's per-state limits (handshake, status,
//! login, configuration, play) plus a strict length-prefix check that rejects
//! prefixes longer than the three bytes the wire format allows, zero/negative
//! lengths, and lengths above the state limit *before* any frame body is
//! buffered.

use crate::error::{Error, Result};
use crate::state::ConnectionState;

/// Maximum bytes of a frame length prefix: a 3-byte `VarInt`.
pub const MAX_FRAME_LENGTH_PREFIX_BYTES: usize = 3;

/// Largest frame length a 3-byte length prefix can encode (`2 097 151`).
pub const MAX_FRAME_LENGTH: usize = 0x1F_FFFF;

/// Handshake-state frame limit (1 KiB).
pub const HANDSHAKE_FRAME_LIMIT: usize = 1024;

/// Handshake-state frame limit when the host may carry forwarding or
/// listener data (32 KiB, matching the maximum 32 767-unit host string).
///
/// This frame limit is binding over
/// [`crate::packet::handshake::Handshake::MAX_FORWARDED_ADDRESS_LEN`]: a
/// 32 767-unit host can encode to more than 32 KiB of UTF-8, so the frame is
/// rejected here before the address cap is ever consulted.
pub const HANDSHAKE_FORWARDED_FRAME_LIMIT: usize = 32 * 1024;

/// Status-state serverbound frame limit (32 B: request and ping fit).
pub const STATUS_FRAME_LIMIT: usize = 32;

/// Status-state clientbound frame limit: the response can carry a 32 767-unit
/// JSON string plus framing.
pub const STATUS_RESPONSE_FRAME_LIMIT: usize = 32 * 1024;

/// Login-state frame limit (32 KiB).
pub const LOGIN_FRAME_LIMIT: usize = 32 * 1024;

/// Configuration-state frame limit (128 KiB).
pub const CONFIGURATION_FRAME_LIMIT: usize = 128 * 1024;

/// Play-state wire frame limit (2 MiB).
pub const PLAY_FRAME_LIMIT: usize = 2 * 1024 * 1024;

/// Play-state decompressed frame limit (8 MiB).
pub const PLAY_UNCOMPRESSED_LIMIT: usize = 8 * 1024 * 1024;

/// Wire and decompressed limits for one connection state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameLimits {
    /// Maximum frame body length (excluding the length prefix).
    pub max_frame: usize,
    /// Maximum decompressed length of a compressed frame.
    pub max_uncompressed: usize,
}

impl FrameLimits {
    /// Creates limits from an explicit wire and decompressed maximum.
    #[must_use]
    pub const fn new(max_frame: usize, max_uncompressed: usize) -> Self {
        Self {
            max_frame,
            max_uncompressed,
        }
    }

    /// Handshake limits for an ordinary (non-forwarded) host.
    #[must_use]
    pub const fn handshake() -> Self {
        Self::new(HANDSHAKE_FRAME_LIMIT, HANDSHAKE_FRAME_LIMIT)
    }

    /// Handshake limits when the host may carry forwarding or listener data.
    #[must_use]
    pub const fn handshake_forwarded() -> Self {
        Self::new(
            HANDSHAKE_FORWARDED_FRAME_LIMIT,
            HANDSHAKE_FORWARDED_FRAME_LIMIT,
        )
    }

    /// Status limits for frames received from an unauthenticated client.
    #[must_use]
    pub const fn status_serverbound() -> Self {
        Self::new(STATUS_FRAME_LIMIT, STATUS_FRAME_LIMIT)
    }

    /// Status limits for frames received from a backend (response + pong).
    #[must_use]
    pub const fn status_clientbound() -> Self {
        Self::new(STATUS_RESPONSE_FRAME_LIMIT, STATUS_RESPONSE_FRAME_LIMIT)
    }

    /// Login limits.
    #[must_use]
    pub const fn login() -> Self {
        Self::new(LOGIN_FRAME_LIMIT, LOGIN_FRAME_LIMIT)
    }

    /// Configuration limits.
    #[must_use]
    pub const fn configuration() -> Self {
        Self::new(CONFIGURATION_FRAME_LIMIT, CONFIGURATION_FRAME_LIMIT)
    }

    /// Play limits with an operator-configured wire cap. The decompressed cap
    /// never drops below [`PLAY_UNCOMPRESSED_LIMIT`] or the wire cap.
    #[must_use]
    pub fn play(max_frame: usize) -> Self {
        let max_frame = max_frame.min(MAX_FRAME_LENGTH);
        Self::new(max_frame, PLAY_UNCOMPRESSED_LIMIT.max(max_frame))
    }

    /// Default limits for `state`. Handshake defaults to the strict 1 KiB
    /// limit; forwarding-capable callers use [`Self::handshake_forwarded`].
    #[must_use]
    pub fn for_state(state: ConnectionState) -> Self {
        match state {
            ConnectionState::Handshaking => Self::handshake(),
            ConnectionState::Status => Self::status_serverbound(),
            ConnectionState::Login => Self::login(),
            ConnectionState::Configuration => Self::configuration(),
            ConnectionState::Play => Self::play(PLAY_FRAME_LIMIT),
        }
    }

    /// Interprets `max` as a wire cap with the default decompressed cap.
    /// Keeps older call sites that pass a plain `usize` working unchanged.
    #[must_use]
    pub fn from_max_frame(max: usize) -> Self {
        Self::new(max, crate::codec::DEFAULT_MAX_UNCOMPRESSED_SIZE.max(max))
    }

    /// Validates the length prefix at the start of `bytes`.
    ///
    /// Returns `Ok(Some((frame_len, prefix_len)))` for a complete, valid
    /// prefix, `Ok(None)` when more prefix bytes are needed, and an error for
    /// a prefix longer than three bytes, a zero/negative length, or a length
    /// above [`Self::max_frame`]. Never allocates and never mutates `bytes`.
    pub fn check_prefix(&self, bytes: &[u8]) -> Result<Option<(usize, usize)>> {
        peek_frame_length(bytes, self.max_frame)
    }

    /// Compression settings for this state at `threshold`.
    #[must_use]
    pub fn compression(&self, threshold: usize) -> crate::codec::CompressionConfig {
        crate::codec::CompressionConfig {
            threshold,
            max_uncompressed_size: self.max_uncompressed,
        }
    }
}

impl From<usize> for FrameLimits {
    fn from(max: usize) -> Self {
        Self::from_max_frame(max)
    }
}

/// Decodes the frame length prefix at the start of `bytes`, capped at
/// [`MAX_FRAME_LENGTH_PREFIX_BYTES`].
///
/// Returns `Ok(Some((frame_len, prefix_len)))` when a complete prefix is
/// present, `Ok(None)` when it is truncated (the caller should read more), and
/// an error for an over-long prefix, a non-positive length, or a length above
/// `max_frame`. The check runs purely on the prefix: a huge claimed length is
/// rejected without waiting for (or allocating) its body.
pub fn peek_frame_length(bytes: &[u8], max_frame: usize) -> Result<Option<(usize, usize)>> {
    let mut value: u32 = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        if index == MAX_FRAME_LENGTH_PREFIX_BYTES {
            return Err(Error::InvalidPacket(format!(
                "frame length prefix exceeds {MAX_FRAME_LENGTH_PREFIX_BYTES} bytes"
            )));
        }
        value |= u32::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            // A 3-byte prefix is at most 2 097 151, so `value` fits `i32`
            // and is non-negative here.
            let length = value as i32;
            if length <= 0 || length as usize > max_frame {
                return Err(Error::InvalidPacketLength {
                    length,
                    max: max_frame,
                });
            }
            return Ok(Some((length as usize, index + 1)));
        }
    }
    // Three continuation bytes mean a fourth byte would be required, which
    // the wire format does not allow.
    if bytes.len() >= MAX_FRAME_LENGTH_PREFIX_BYTES {
        return Err(Error::InvalidPacket(format!(
            "frame length prefix exceeds {MAX_FRAME_LENGTH_PREFIX_BYTES} bytes"
        )));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefix(length: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut value = length as u32;
        loop {
            let mut byte = (value & 0x7F) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return out;
            }
        }
    }

    #[test]
    fn every_state_accepts_exactly_at_limit_and_rejects_one_above() {
        let states = [
            FrameLimits::handshake(),
            FrameLimits::handshake_forwarded(),
            FrameLimits::status_serverbound(),
            FrameLimits::status_clientbound(),
            FrameLimits::login(),
            FrameLimits::configuration(),
            FrameLimits::play(PLAY_FRAME_LIMIT),
        ];
        for limits in states {
            let at = prefix(limits.max_frame);
            assert_eq!(
                limits.check_prefix(&at).unwrap(),
                Some((limits.max_frame, at.len())),
                "limit {} must accept its own maximum",
                limits.max_frame
            );
            let above = prefix(limits.max_frame + 1);
            assert!(
                limits.check_prefix(&above).is_err(),
                "limit {} must reject one byte above",
                limits.max_frame
            );
        }
    }

    #[test]
    fn status_rejects_a_33_byte_frame() {
        let limits = FrameLimits::status_serverbound();
        let frame = prefix(33);
        assert!(matches!(
            limits.check_prefix(&frame),
            Err(Error::InvalidPacketLength {
                length: 33,
                max: STATUS_FRAME_LIMIT
            })
        ));
        // Exactly 32 is the largest accepted status frame.
        assert_eq!(limits.check_prefix(&prefix(32)).unwrap(), Some((32, 1)));
    }

    #[test]
    fn four_byte_prefix_zero_and_negative_lengths_are_rejected() {
        // Non-minimal 4-byte encoding of 1.
        let four = [0x81, 0x80, 0x80, 0x00];
        assert!(matches!(
            peek_frame_length(&four, MAX_FRAME_LENGTH),
            Err(Error::InvalidPacket(_))
        ));
        // Zero and a 5-byte negative (-1) encoding.
        assert!(matches!(
            peek_frame_length(&[0x00], MAX_FRAME_LENGTH),
            Err(Error::InvalidPacketLength { length: 0, .. })
        ));
        let negative = [0xFF, 0xFF, 0xFF, 0xFF, 0x0F];
        assert!(peek_frame_length(&negative, MAX_FRAME_LENGTH).is_err());
    }

    #[test]
    fn truncated_prefix_reports_incomplete_without_touching_input() {
        let partial = [0x80, 0x80];
        assert_eq!(peek_frame_length(&partial, MAX_FRAME_LENGTH).unwrap(), None);
        assert_eq!(partial, [0x80, 0x80]);
        assert_eq!(peek_frame_length(&[], MAX_FRAME_LENGTH).unwrap(), None);
    }

    #[test]
    fn maximal_three_byte_prefix_is_accepted() {
        assert_eq!(MAX_FRAME_LENGTH, 2_097_151);
        let encoded = [0xFF, 0xFF, 0x7F];
        assert_eq!(
            peek_frame_length(&encoded, MAX_FRAME_LENGTH).unwrap(),
            Some((MAX_FRAME_LENGTH, 3))
        );
    }

    #[test]
    fn huge_claimed_length_fails_from_prefix_alone() {
        // A play-state prefix claiming more than 8 MiB is rejected even
        // though no body bytes were buffered.
        let limits = FrameLimits::play(PLAY_FRAME_LIMIT);
        let encoded = prefix(PLAY_FRAME_LIMIT + 1);
        assert!(limits.check_prefix(&encoded).is_err());
    }

    #[test]
    fn for_state_maps_each_connection_state() {
        assert_eq!(
            FrameLimits::for_state(ConnectionState::Handshaking),
            FrameLimits::handshake()
        );
        assert_eq!(
            FrameLimits::for_state(ConnectionState::Status),
            FrameLimits::status_serverbound()
        );
        assert_eq!(
            FrameLimits::for_state(ConnectionState::Login),
            FrameLimits::login()
        );
        assert_eq!(
            FrameLimits::for_state(ConnectionState::Configuration),
            FrameLimits::configuration()
        );
        assert_eq!(
            FrameLimits::for_state(ConnectionState::Play),
            FrameLimits::play(PLAY_FRAME_LIMIT)
        );
    }

    #[test]
    fn from_usize_keeps_legacy_wire_cap() {
        let limits = FrameLimits::from(65_536usize);
        assert_eq!(limits.max_frame, 65_536);
        assert_eq!(
            limits.max_uncompressed,
            crate::codec::DEFAULT_MAX_UNCOMPRESSED_SIZE
        );
    }
}
