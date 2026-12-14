//! Recording of one Configuration exchange for silent reconnect replay.
//!
//! While a session is in Configuration state the recorder hashes every
//! deterministic clientbound packet (see
//! [`ProtocolReconnectIds::is_deterministic_config_packet`]) into the
//! transcript hash and stores the serverbound replies a silent reconnect
//! must replay verbatim (client information, brand/custom payloads, cookie
//! replies, resource-pack responses, known-packs reply). Stored replies are
//! capped at `max_bytes`; overflowing discards every buffer and marks the
//! transcript unavailable for replay, forcing a fast-reconfigure fallback.

use std::net::SocketAddr;

use sha2::{Digest, Sha256};

use super::protocol_ids::ProtocolReconnectIds;

/// Resource-pack UUID -> recorded `sb_resource_pack_response` payloads.
pub type ResourcePackReplyMap = Vec<([u8; 16], Vec<Box<[u8]>>)>;

/// Maximum identifier length accepted when decoding a string prefix.
const MAX_ID_LEN: usize = 32_767;
/// Plugin-message channel whose reply is stored as the client brand.
const BRAND_CHANNEL: &str = "minecraft:brand";

/// Reads the VarInt-length UTF-8 string prefix of `payload`, returning
/// `None` when the payload does not start with a well-formed string.
fn read_string_prefix(payload: &[u8]) -> Option<String> {
    let mut buf = payload;
    rad_core::types::read_string(&mut buf, MAX_ID_LEN).ok()
}

/// Finalized record of one Configuration exchange.
#[derive(Debug)]
pub struct ConfigTranscript {
    /// SHA-256 over the deterministic clientbound Configuration packets.
    pub server_config_hash: [u8; 32],
    /// Backend the transcript was recorded against.
    pub backend_addr: SocketAddr,
    /// Protocol version the transcript was recorded at.
    pub protocol: i32,
    /// Whether stored replies overflowed the byte cap (or were discarded),
    /// so silent replay is impossible and the caller must fall back.
    pub replay_unavailable: bool,
    /// Raw serverbound Client Information payload.
    pub client_info: Option<Box<[u8]>>,
    /// Raw serverbound Plugin Message payload for `minecraft:brand`.
    pub client_brand: Option<Box<[u8]>>,
    /// Raw serverbound Select Known Packs reply payload.
    pub known_packs_reply: Option<Box<[u8]>>,
    /// `(key, raw payload)` serverbound Cookie Response replies, in order.
    pub cookie_replies: Vec<(Box<str>, Box<[u8]>)>,
    /// Resource-pack UUID -> raw Resource Pack Response payloads, in order.
    pub resource_pack_replies: ResourcePackReplyMap,
    /// `(channel, raw payload)` non-brand serverbound Plugin Message replies.
    pub custom_payload_replies: Vec<(Box<str>, Box<[u8]>)>,
}

/// Records one Configuration exchange; see the module docs.
pub struct TranscriptRecorder {
    ids: &'static ProtocolReconnectIds,
    hasher: Sha256,
    used_bytes: usize,
    max_bytes: usize,
    overflow: bool,
    client_info: Option<Box<[u8]>>,
    client_brand: Option<Box<[u8]>>,
    known_packs_reply: Option<Box<[u8]>>,
    cookie_replies: Vec<(Box<str>, Box<[u8]>)>,
    resource_pack_replies: ResourcePackReplyMap,
    custom_payload_replies: Vec<(Box<str>, Box<[u8]>)>,
}

impl TranscriptRecorder {
    /// Creates a recorder for `ids` storing at most `max_bytes` of
    /// serverbound reply payload.
    #[must_use]
    pub fn new(ids: &'static ProtocolReconnectIds, max_bytes: usize) -> Self {
        Self {
            ids,
            hasher: Sha256::new(),
            used_bytes: 0,
            max_bytes,
            overflow: false,
            client_info: None,
            client_brand: None,
            known_packs_reply: None,
            cookie_replies: Vec::new(),
            resource_pack_replies: Vec::new(),
            custom_payload_replies: Vec::new(),
        }
    }

    /// Whether the stored-reply byte cap has been exceeded.
    #[must_use]
    #[allow(dead_code)] // exercised by unit tests; session code reads eplay_unavailable instead
    pub fn is_overflow(&self) -> bool {
        self.overflow
    }

    fn clear_replies(&mut self) {
        self.client_info = None;
        self.client_brand = None;
        self.known_packs_reply = None;
        self.cookie_replies.clear();
        self.resource_pack_replies.clear();
        self.custom_payload_replies.clear();
    }

    /// Accounts and (when applicable) stores one serverbound Configuration
    /// payload. Clientbound-independent: only stored replies are capped.
    pub fn observe_serverbound(&mut self, id: i32, payload: &[u8]) {
        if self.overflow {
            return;
        }
        let delta = payload.len();
        if self.used_bytes.saturating_add(delta) > self.max_bytes {
            self.overflow = true;
            self.clear_replies();
            return;
        }
        self.used_bytes += delta;

        if id == self.ids.sb_client_info {
            self.client_info = Some(payload.into());
        } else if id == self.ids.sb_plugin_message {
            if let Some(channel) = read_string_prefix(payload) {
                if channel == BRAND_CHANNEL {
                    self.client_brand = Some(payload.into());
                } else {
                    self.custom_payload_replies
                        .push((channel.into_boxed_str(), payload.into()));
                }
            }
        } else if id == self.ids.sb_cookie_response {
            if let Some(key) = read_string_prefix(payload) {
                self.cookie_replies
                    .push((key.into_boxed_str(), payload.into()));
            }
        } else if id == self.ids.sb_resource_pack_response {
            if payload.len() >= 16 {
                let mut uuid = [0u8; 16];
                uuid.copy_from_slice(&payload[..16]);
                match self
                    .resource_pack_replies
                    .iter_mut()
                    .find(|(existing, _)| *existing == uuid)
                {
                    Some((_, replies)) => replies.push(payload.into()),
                    None => self
                        .resource_pack_replies
                        .push((uuid, vec![payload.into()])),
                }
            }
        } else if id == self.ids.sb_known_packs {
            self.known_packs_reply = Some(payload.into());
        }
        // All other serverbound packets only consume cap budget.
    }

    /// Hashes one clientbound Configuration payload when it is a
    /// deterministic configuration packet; session-scoped packets
    /// (keepalive, ping, ...) never enter the transcript hash.
    pub fn observe_clientbound(&mut self, id: i32, payload: &[u8]) {
        if self.overflow {
            return;
        }
        if self.ids.is_deterministic_config_packet(id) {
            self.hasher.update(id.to_be_bytes());
            self.hasher.update(
                u32::try_from(payload.len())
                    .unwrap_or(u32::MAX)
                    .to_be_bytes(),
            );
            self.hasher.update(payload);
        }
    }

    /// Consumes the recorder into a finalized [`ConfigTranscript`].
    pub fn finalize(self, backend_addr: SocketAddr, protocol: i32) -> ConfigTranscript {
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&self.hasher.finalize());
        ConfigTranscript {
            server_config_hash: hash,
            backend_addr,
            protocol,
            replay_unavailable: self.overflow,
            client_info: self.client_info,
            client_brand: self.client_brand,
            known_packs_reply: self.known_packs_reply,
            cookie_replies: self.cookie_replies,
            resource_pack_replies: self.resource_pack_replies,
            custom_payload_replies: self.custom_payload_replies,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> &'static ProtocolReconnectIds {
        ProtocolReconnectIds::for_version(777).unwrap()
    }

    fn addr() -> SocketAddr {
        "127.0.0.1:25566".parse().unwrap()
    }

    fn string_prefixed(s: &str, rest: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut len = s.len();
        loop {
            let mut byte = (len & 0x7F) as u8;
            len >>= 7;
            if len != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if len == 0 {
                break;
            }
        }
        out.extend_from_slice(s.as_bytes());
        out.extend_from_slice(rest);
        out
    }

    #[test]
    fn differing_keepalive_and_ping_do_not_change_hash() {
        let ids = ids();
        let mut a = TranscriptRecorder::new(ids, 65_536);
        let mut b = TranscriptRecorder::new(ids, 65_536);
        for rec in [&mut a, &mut b] {
            rec.observe_clientbound(ids.cb_registry_data, b"registry-bytes");
            rec.observe_clientbound(ids.cb_plugin_message, b"plugin-bytes");
        }
        a.observe_clientbound(ids.cb_keep_alive, &[0, 0, 0, 1]);
        a.observe_clientbound(ids.cb_ping, &[0, 0, 0, 2]);
        b.observe_clientbound(ids.cb_keep_alive, &[9, 9, 9, 9]);
        b.observe_clientbound(ids.cb_ping, &[8, 8, 8, 8]);
        let ta = a.finalize(addr(), 777);
        let tb = b.finalize(addr(), 777);
        assert_eq!(ta.server_config_hash, tb.server_config_hash);
        assert!(!ta.replay_unavailable);
    }

    #[test]
    fn one_byte_change_in_deterministic_packets_changes_hash() {
        let ids = ids();
        for (id, base) in [
            (ids.cb_registry_data, b"registry-data".as_slice()),
            (ids.cb_add_resource_pack, b"add-resource-pack".as_slice()),
            (ids.cb_plugin_message, b"plugin-message!".as_slice()),
        ] {
            let mut changed = base.to_vec();
            if let Some(last) = changed.last_mut() {
                *last ^= 0x01;
            }
            let mut a = TranscriptRecorder::new(ids, 65_536);
            a.observe_clientbound(id, base);
            let mut b = TranscriptRecorder::new(ids, 65_536);
            b.observe_clientbound(id, &changed);
            assert_ne!(
                a.finalize(addr(), 777).server_config_hash,
                b.finalize(addr(), 777).server_config_hash,
                "packet 0x{id:02X}"
            );
        }
    }

    #[test]
    fn overflow_marks_unavailable_and_clears_buffers() {
        let ids = ids();
        let mut rec = TranscriptRecorder::new(ids, 16);
        rec.observe_serverbound(ids.sb_client_info, &[1u8; 10]);
        assert!(!rec.is_overflow());
        rec.observe_serverbound(ids.sb_plugin_message, &string_prefixed("x:y", &[0u8; 8]));
        assert!(rec.is_overflow());

        // Further observations cannot resurrect stored replies.
        rec.observe_serverbound(ids.sb_client_info, &[2u8; 4]);
        let t = rec.finalize(addr(), 777);
        assert!(t.replay_unavailable);
        assert!(t.client_info.is_none());
        assert!(t.client_brand.is_none());
        assert!(t.known_packs_reply.is_none());
        assert!(t.cookie_replies.is_empty());
        assert!(t.resource_pack_replies.is_empty());
        assert!(t.custom_payload_replies.is_empty());
    }

    #[test]
    fn stores_serverbound_replies_by_kind() {
        let ids = ids();
        let mut rec = TranscriptRecorder::new(ids, 65_536);
        let brand = string_prefixed("minecraft:brand", b"\x07vanilla");
        rec.observe_serverbound(ids.sb_plugin_message, &brand);
        let custom = string_prefixed("somewhere:channel", b"payload");
        rec.observe_serverbound(ids.sb_plugin_message, &custom);
        let cookie = string_prefixed("my-cookie", &[9, 9]);
        rec.observe_serverbound(ids.sb_cookie_response, &cookie);
        let mut rp1 = vec![0xABu8; 16];
        rp1.extend_from_slice(&[1, 2, 3]);
        let mut rp2 = vec![0xABu8; 16];
        rp2.extend_from_slice(&[4, 5]);
        rec.observe_serverbound(ids.sb_resource_pack_response, &rp1);
        rec.observe_serverbound(ids.sb_resource_pack_response, &rp2);
        rec.observe_serverbound(ids.sb_known_packs, &[7, 7, 7]);
        rec.observe_serverbound(ids.sb_client_info, &[3, 3]);

        let t = rec.finalize(addr(), 777);
        assert!(!t.replay_unavailable);
        assert_eq!(t.client_brand.as_deref(), Some(brand.as_slice()));
        assert_eq!(
            t.custom_payload_replies,
            vec![("somewhere:channel".into(), Box::from(custom.as_slice()))]
        );
        assert_eq!(
            t.cookie_replies,
            vec![("my-cookie".into(), Box::from(cookie.as_slice()))]
        );
        assert_eq!(t.resource_pack_replies.len(), 1);
        assert_eq!(t.resource_pack_replies[0].0, [0xAB; 16]);
        assert_eq!(t.resource_pack_replies[0].1.len(), 2);
        assert_eq!(t.known_packs_reply.as_deref(), Some([7, 7, 7].as_slice()));
        assert_eq!(t.client_info.as_deref(), Some([3, 3].as_slice()));
    }
}
