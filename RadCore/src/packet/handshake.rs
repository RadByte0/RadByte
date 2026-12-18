//! Handshaking state packets.

use bytes::{Buf, BufMut};

use crate::error::{Error, Result};
use crate::packet::{Packet, PacketDirection};
use crate::state::ConnectionState;
use crate::types::{Decode, Encode, VarInt, read_string, write_string};

/// Intent carried by the `Handshake` packet's `next_state` field.
///
/// [`ConnectionState`] cannot represent the transfer intent (it collapses
/// `3` into `Login`), so callers that must keep `2` and `3` distinct decode
/// and re-encode through this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandshakeIntent {
    /// Server list ping (`next_state = 1`).
    Status,
    /// Ordinary login (`next_state = 2`).
    Login,
    /// Transfer login (`next_state = 3`, 1.20.5+): the client was moved here
    /// by another server and must not be re-encoded as a plain login.
    Transfer,
}

impl HandshakeIntent {
    /// Parses the raw `next_state` value.
    pub fn from_wire(value: i32) -> Result<Self> {
        match value {
            1 => Ok(Self::Status),
            2 => Ok(Self::Login),
            3 => Ok(Self::Transfer),
            other => Err(Error::InvalidState(other)),
        }
    }

    /// Raw `next_state` wire value for this intent.
    #[must_use]
    pub const fn wire_id(self) -> i32 {
        match self {
            Self::Status => 1,
            Self::Login => 2,
            Self::Transfer => 3,
        }
    }

    /// Connection state entered after the handshake. Both login intents
    /// enter the Login state; only the intent itself distinguishes them.
    #[must_use]
    pub const fn connection_state(self) -> ConnectionState {
        match self {
            Self::Status => ConnectionState::Status,
            Self::Login | Self::Transfer => ConnectionState::Login,
        }
    }
}

/// Serverbound `Handshake` packet (`0x00`).
///
/// Sent immediately by the client after opening a TCP connection to indicate
/// protocol version, target hostname/port, and the next [`ConnectionState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    /// Minecraft protocol version number (e.g., `777` for 26.3).
    pub protocol_version: VarInt,
    /// Hostname or IP address used by the client to connect.
    pub server_address: String,
    /// TCP port used by the client.
    pub server_port: u16,
    /// Requested next state (`1` = Status, `2` = Login, `3` = Transfer is
    /// collapsed to Login; use [`HandshakeIntent`] to keep it distinct).
    pub next_state: ConnectionState,
}

impl Handshake {
    /// Maximum allowed length of `server_address` in the Minecraft protocol
    /// for an ordinary handshake.
    pub const MAX_ADDRESS_LEN: usize = 255;

    /// Maximum allowed length when legacy forwarding or a handshake listener
    /// may embed data in the host field.
    ///
    /// This is a field-level cap, not the wire cap: the forwarding-capable
    /// handshake frame limit (32 KiB,
    /// [`crate::packet::limits::HANDSHAKE_FORWARDED_FRAME_LIMIT`]) is binding,
    /// so a host near this UTF-16 limit may already be rejected as a frame.
    pub const MAX_FORWARDED_ADDRESS_LEN: usize = 32_767;

    /// Worst-case UTF-8 bytes for `max_utf16` UTF-16 code units (3 bytes per
    /// unit, or 4 bytes for a surrogate pair).
    const fn max_address_bytes(max_utf16: usize) -> usize {
        max_utf16.saturating_mul(3)
    }

    /// Raw `next_state` integer representation for wire encoding.
    ///
    /// Transfer is not representable through [`ConnectionState`]; use
    /// [`Self::encode_body_with_intent`] when it must be preserved.
    #[must_use]
    pub const fn next_state_id(&self) -> i32 {
        match self.next_state {
            ConnectionState::Status => 1,
            ConnectionState::Login => 2,
            _ => 2,
        }
    }

    /// Zero-allocation fast-path to inspect `next_state` directly from a raw
    /// `Handshake` payload, accepting a host of up to 255 UTF-16 units.
    pub fn peek_next_state(payload: &[u8]) -> Result<ConnectionState> {
        Self::peek_intent(payload).map(HandshakeIntent::connection_state)
    }

    /// [`Self::peek_next_state`] with an explicit host length limit.
    pub fn peek_next_state_with_limit(
        payload: &[u8],
        max_address_utf16: usize,
    ) -> Result<ConnectionState> {
        Self::peek_intent_with_limit(payload, max_address_utf16)
            .map(HandshakeIntent::connection_state)
    }

    /// Zero-allocation fast-path returning the full handshake intent
    /// (distinguishing login from transfer) from a raw `Handshake` payload.
    pub fn peek_intent(payload: &[u8]) -> Result<HandshakeIntent> {
        Self::peek_intent_with_limit(payload, Self::MAX_ADDRESS_LEN)
    }

    /// [`Self::peek_intent`] with an explicit host length limit.
    pub fn peek_intent_with_limit(
        mut payload: &[u8],
        max_address_utf16: usize,
    ) -> Result<HandshakeIntent> {
        let _protocol_version = VarInt::decode(&mut payload)?;
        let addr_len = VarInt::decode(&mut payload)?.0;
        let max_bytes = Self::max_address_bytes(max_address_utf16);
        if addr_len < 0 || (addr_len as usize) > max_bytes {
            return Err(Error::InvalidString(format!(
                "handshake address byte length {addr_len} out of range"
            )));
        }
        let addr_len = addr_len as usize;
        let needed = addr_len + 2;
        if payload.len() < needed {
            return Err(Error::UnexpectedEof {
                needed: needed - payload.len(),
            });
        }
        let addr_bytes = &payload[..addr_len];
        let addr =
            core::str::from_utf8(addr_bytes).map_err(|e| Error::InvalidString(e.to_string()))?;
        if addr.encode_utf16().count() > max_address_utf16 {
            return Err(Error::InvalidString(format!(
                "handshake address exceeds {max_address_utf16} UTF-16 code units"
            )));
        }
        payload.advance(needed);
        let next_state_raw = VarInt::decode(&mut payload)?.0;
        HandshakeIntent::from_wire(next_state_raw)
    }

    /// Decodes a handshake body with an explicit host length limit.
    pub fn decode_body_with_address_limit(
        buf: &mut impl Buf,
        max_address_utf16: usize,
    ) -> Result<Self> {
        let protocol_version = VarInt::decode(buf)?;
        let server_address = read_string(buf, max_address_utf16)?;
        let server_port = u16::decode(buf)?;
        let next_state_raw = VarInt::decode(buf)?.0;
        let next_state = ConnectionState::from_handshake_next_state(next_state_raw)?;

        Ok(Self {
            protocol_version,
            server_address,
            server_port,
            next_state,
        })
    }

    /// Decodes a handshake body, returning the raw intent alongside the
    /// packet so `2` (login) and `3` (transfer) stay distinct.
    pub fn decode_body_with_intent(
        buf: &mut impl Buf,
        max_address_utf16: usize,
    ) -> Result<(Self, HandshakeIntent)> {
        let protocol_version = VarInt::decode(buf)?;
        let server_address = read_string(buf, max_address_utf16)?;
        let server_port = u16::decode(buf)?;
        let next_state_raw = VarInt::decode(buf)?.0;
        let intent = HandshakeIntent::from_wire(next_state_raw)?;
        Ok((
            Self {
                protocol_version,
                server_address,
                server_port,
                next_state: intent.connection_state(),
            },
            intent,
        ))
    }

    /// Encodes this handshake with an explicit intent, preserving transfer.
    pub fn encode_body_with_intent(
        &self,
        buf: &mut impl BufMut,
        intent: HandshakeIntent,
        max_address_utf16: usize,
    ) -> Result<()> {
        self.protocol_version.encode(buf)?;
        write_string(buf, &self.server_address, max_address_utf16)?;
        self.server_port.encode(buf)?;
        VarInt(intent.wire_id()).encode(buf)?;
        Ok(())
    }

    /// Encodes a complete framed handshake (packet ID + body) with an explicit
    /// intent and host length limit into `dst`.
    pub fn encode_with_intent(
        &self,
        intent: HandshakeIntent,
        max_address_utf16: usize,
        dst: &mut bytes::BytesMut,
    ) -> Result<()> {
        let mut body = bytes::BytesMut::new();
        self.encode_body_with_intent(&mut body, intent, max_address_utf16)?;
        crate::codec::encode_frame(Self::ID, &body, dst)
    }
}

impl Packet for Handshake {
    const ID: i32 = 0x00;
    const STATE: ConnectionState = ConnectionState::Handshaking;
    const DIRECTION: PacketDirection = PacketDirection::Serverbound;

    fn decode_body(buf: &mut impl Buf) -> Result<Self> {
        Self::decode_body_with_address_limit(buf, Self::MAX_ADDRESS_LEN)
    }

    fn encode_body(&self, buf: &mut impl BufMut) -> Result<()> {
        self.protocol_version.encode(buf)?;
        write_string(buf, &self.server_address, Self::MAX_ADDRESS_LEN)?;
        self.server_port.encode(buf)?;
        VarInt(self.next_state_id()).encode(buf)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use bytes::BytesMut;

    use super::*;

    #[test]
    fn handshake_roundtrip() {
        let packet = Handshake {
            protocol_version: VarInt(769),
            server_address: "play.radbyte.xyz".into(),
            server_port: 25565,
            next_state: ConnectionState::Status,
        };

        let mut buf = BytesMut::new();
        packet.encode_body(&mut buf).unwrap();
        let decoded = Handshake::decode_body(&mut buf).unwrap();
        assert_eq!(decoded, packet);
    }

    #[test]
    fn intent_roundtrip_preserves_status_login_and_transfer() {
        for intent in [
            HandshakeIntent::Status,
            HandshakeIntent::Login,
            HandshakeIntent::Transfer,
        ] {
            let hs = Handshake {
                protocol_version: VarInt(777),
                server_address: "example.org".into(),
                server_port: 25565,
                next_state: intent.connection_state(),
            };
            let mut buf = BytesMut::new();
            hs.encode_body_with_intent(&mut buf, intent, Handshake::MAX_ADDRESS_LEN)
                .unwrap();
            // The raw wire value survives the round trip (transfer stays 3).
            let payload = buf.clone();
            assert_eq!(Handshake::peek_intent(&payload).unwrap(), intent);
            let (decoded, decoded_intent) =
                Handshake::decode_body_with_intent(&mut buf, Handshake::MAX_ADDRESS_LEN).unwrap();
            assert_eq!(decoded, hs);
            assert_eq!(decoded_intent, intent);
            assert_eq!(decoded_intent.wire_id(), intent.wire_id());
        }
    }

    #[test]
    fn unknown_intent_is_rejected() {
        assert!(matches!(
            HandshakeIntent::from_wire(0),
            Err(Error::InvalidState(0))
        ));
        assert!(matches!(
            HandshakeIntent::from_wire(4),
            Err(Error::InvalidState(4))
        ));
    }

    #[test]
    fn forwarded_host_of_1000_units_decodes_only_with_raised_limit() {
        let host = "a".repeat(1000);
        let hs = Handshake {
            protocol_version: VarInt(777),
            server_address: host,
            server_port: 25565,
            next_state: ConnectionState::Login,
        };
        let mut buf = BytesMut::new();
        hs.encode_body_with_intent(&mut buf, HandshakeIntent::Login, 32_767)
            .unwrap();
        let payload = buf.clone();

        // Default 255-unit path rejects it.
        assert!(Handshake::decode_body(&mut buf.clone()).is_err());
        assert!(Handshake::peek_next_state(&payload).is_err());

        // Raised limit accepts it.
        let decoded = Handshake::decode_body_with_address_limit(&mut buf.clone(), 32_767).unwrap();
        assert_eq!(decoded.server_address.len(), 1000);
        assert_eq!(
            Handshake::peek_next_state_with_limit(&payload, 32_767).unwrap(),
            ConnectionState::Login
        );
    }

    #[test]
    fn host_limit_is_counted_in_utf16_units_and_capped_exactly() {
        // 16 383 supplementary chars = 32 766 UTF-16 units: accepted.
        let host = "\u{1F600}".repeat(16_383);
        let hs = Handshake {
            protocol_version: VarInt(777),
            server_address: host.clone(),
            server_port: 25565,
            next_state: ConnectionState::Login,
        };
        let mut buf = BytesMut::new();
        hs.encode_body_with_intent(
            &mut buf,
            HandshakeIntent::Login,
            Handshake::MAX_FORWARDED_ADDRESS_LEN,
        )
        .unwrap();
        assert!(
            Handshake::decode_body_with_address_limit(
                &mut buf.clone(),
                Handshake::MAX_FORWARDED_ADDRESS_LEN
            )
            .is_ok()
        );

        // 32 768 units: rejected by the UTF-16 cap. The complete body is
        // encoded so the failure can only come from the address check, and
        // the 32 768 ASCII bytes stay below the 3-bytes-per-unit byte cap.
        let too_long_host = "a".repeat(32_768);
        let mut too_long = BytesMut::new();
        VarInt(777).encode(&mut too_long).unwrap();
        write_string(&mut too_long, &too_long_host, 32_768).unwrap();
        25565u16.encode(&mut too_long).unwrap();
        VarInt(2).encode(&mut too_long).unwrap();
        let err = Handshake::decode_body_with_address_limit(&mut too_long, 32_767)
            .expect_err("32768 UTF-16 units must exceed the forwarded cap");
        assert!(
            matches!(&err, Error::InvalidString(msg) if msg.contains("UTF-16")),
            "expected the UTF-16 cap error, got {err:?}"
        );
    }
}
