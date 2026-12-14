//! Tracking of client-visible Play UI state (tab list, boss bars) seen
//! on the clientbound stream, so it can be cleaned up with synthetic
//! packets when a session is re-routed to another backend.

use bytes::BytesMut;
use rad_core::codec::encode_packet_with_compression_level;
use rad_core::packet::play::{BossBar, BossBarAction, PlayerInfoRemove};
use rad_core::prelude::Packet;
use rustc_hash::FxHashSet;
use uuid::Uuid;

use super::protocol_ids::ProtocolReconnectIds;

/// Maximum tab-list UUIDs tracked before the tracker gives up (`overflow`).
pub const MAX_TRACKED_TAB_UUIDS: usize = 2048;
/// Maximum boss bars tracked before the tracker gives up (`overflow`).
pub const MAX_TRACKED_BOSSBARS: usize = 64;

/// Upper bound accepted for a single skipped length-prefixed string/byte-array.
const MAX_SKIP_LEN: usize = 1 << 20;
/// Maximum nesting depth accepted by the network-NBT skipper.
const MAX_NBT_DEPTH: u32 = 512;
/// Chunk size for emitted `PlayerInfoRemove` packets.
const PLAYER_INFO_REMOVE_CHUNK: usize = 1024;

/// Tracks tab-list UUIDs and boss-bar UUIDs observed in clientbound Play
/// packets. Parsing is a zero-allocation cursor over the payload: fields
/// are skipped, never materialised. Any malformed or oversized input flips
/// [`PlayUiTracker::overflow`] and stops further tracking (the caller then
/// skips cleanup emission rather than sending a partial/incorrect set);
/// it never panics.
pub struct PlayUiTracker {
    enabled: bool,
    ids: Option<&'static ProtocolReconnectIds>,
    tab_uuids: Option<FxHashSet<[u8; 16]>>,
    bossbars: Option<FxHashSet<[u8; 16]>>,
    /// Set when tracked state exceeded a bound or a packet failed to parse.
    pub overflow: bool,
}

impl PlayUiTracker {
    /// Creates a tracker. When `enabled` is false (or `ids` is `None`) the
    /// tracker is inert and allocates nothing; both sets are created lazily
    /// on first insert.
    #[must_use]
    pub fn new(enabled: bool, ids: Option<&'static ProtocolReconnectIds>) -> Self {
        Self {
            enabled,
            ids,
            tab_uuids: None,
            bossbars: None,
            overflow: false,
        }
    }

    /// Convenience constructor for a disabled (zero-cost) tracker.
    #[must_use]
    #[allow(dead_code)] // test/inspection API; hot path uses fields directly
    pub fn disabled() -> Self {
        Self::new(false, None)
    }

    /// Clears both tracked sets and the overflow flag.
    pub fn reset(&mut self) {
        if let Some(set) = &mut self.tab_uuids {
            set.clear();
        }
        if let Some(set) = &mut self.bossbars {
            set.clear();
        }
        self.overflow = false;
    }

    /// Whether this tracker observes packets.
    #[must_use]
    #[allow(dead_code)] // test/inspection API; hot path uses fields directly
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enables/disables observation (reconnect mode can change on reload;
    /// disabling also drops tracked state so a later silent replay never
    /// emits cleanup for a session tracked under the other mode).
    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled && !enabled {
            self.reset();
        }
        self.enabled = enabled;
    }

    /// Whether `id` is a Play packet this tracker inspects. The play hot
    /// path uses this to force a full decode for these packets instead of
    /// the raw-forward peek shortcut.
    #[must_use]
    pub fn observes_packet(&self, id: i32) -> bool {
        self.enabled
            && !self.overflow
            && self.ids.is_some_and(|ids| {
                id == ids.play_cb_boss_bar
                    || id == ids.play_cb_player_info_remove
                    || id == ids.play_cb_player_info_update
            })
    }

    /// Number of tab-list UUIDs currently tracked.
    #[must_use]
    #[allow(dead_code)] // test/inspection API; hot path uses fields directly
    pub fn tab_count(&self) -> usize {
        self.tab_uuids.as_ref().map_or(0, FxHashSet::len)
    }

    /// Number of boss bars currently tracked.
    #[must_use]
    #[allow(dead_code)] // test/inspection API; hot path uses fields directly
    pub fn bossbar_count(&self) -> usize {
        self.bossbars.as_ref().map_or(0, FxHashSet::len)
    }

    /// Whether `uuid` is currently tracked as a tab-list entry.
    #[must_use]
    #[allow(dead_code)] // test/inspection API; hot path uses fields directly
    pub fn has_tab_uuid(&self, uuid: &[u8; 16]) -> bool {
        self.tab_uuids
            .as_ref()
            .is_some_and(|set| set.contains(uuid))
    }

    /// Whether `uuid` is currently tracked as a boss bar.
    #[must_use]
    #[allow(dead_code)] // test/inspection API; hot path uses fields directly
    pub fn has_bossbar(&self, uuid: &[u8; 16]) -> bool {
        self.bossbars.as_ref().is_some_and(|set| set.contains(uuid))
    }

    /// Observes one clientbound Play packet body (no frame prefix, no
    /// packet-ID VarInt). Only `BossBar`, `PlayerInfoRemove`, and
    /// `PlayerInfoUpdate` (per the configured protocol IDs) are inspected;
    /// everything else is ignored.
    pub fn observe_clientbound(&mut self, id: i32, payload: &[u8]) {
        if !self.enabled || self.overflow {
            return;
        }
        let Some(ids) = self.ids else {
            return;
        };

        if id == ids.play_cb_boss_bar {
            self.observe_boss_bar(payload);
        } else if id == ids.play_cb_player_info_remove {
            self.observe_player_info_remove(payload);
        } else if id == ids.play_cb_player_info_update {
            self.observe_player_info_update(payload);
        }
    }

    fn observe_boss_bar(&mut self, payload: &[u8]) {
        if payload.len() < 16 + 1 {
            self.overflow = true;
            return;
        }
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&payload[..16]);
        let mut cur = &payload[16..];
        let action = match read_varint(&mut cur) {
            Ok(action) => action,
            Err(()) => {
                self.overflow = true;
                return;
            }
        };
        match action {
            // Add: track. The rest of the body (title/health/style) is
            // irrelevant for cleanup and deliberately not parsed.
            0 => {
                let already = self
                    .bossbars
                    .as_ref()
                    .is_some_and(|set| set.contains(&uuid));
                if already {
                    return;
                }
                let set = self.bossbars.get_or_insert_with(FxHashSet::default);
                if set.len() >= MAX_TRACKED_BOSSBARS {
                    self.overflow = true;
                    return;
                }
                set.insert(uuid);
            }
            1 => {
                if let Some(set) = &mut self.bossbars {
                    set.remove(&uuid);
                }
            }
            // UpdateHealth/Title/Style/Flags: no membership change.
            2..=5 => {}
            _ => {
                self.overflow = true;
            }
        }
    }

    fn observe_player_info_remove(&mut self, payload: &[u8]) {
        let mut cur = payload;
        let count = match read_varint(&mut cur) {
            Ok(count) if (0..=4096).contains(&count) => count,
            _ => {
                self.overflow = true;
                return;
            }
        };
        for _ in 0..count {
            let bytes = match read_bytes(&mut cur, 16) {
                Ok(bytes) => bytes,
                Err(()) => {
                    self.overflow = true;
                    return;
                }
            };
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(bytes);
            if let Some(set) = &mut self.tab_uuids {
                set.remove(&uuid);
            }
        }
    }

    fn observe_player_info_update(&mut self, payload: &[u8]) {
        let mut cur = payload;
        let mask = match read_u8(&mut cur) {
            Ok(mask) => mask,
            Err(()) => {
                self.overflow = true;
                return;
            }
        };
        let count = match read_varint(&mut cur) {
            Ok(count) if (0..=4096).contains(&count) => count,
            _ => {
                self.overflow = true;
                return;
            }
        };

        for _ in 0..count {
            let bytes = match read_bytes(&mut cur, 16) {
                Ok(bytes) => bytes,
                Err(()) => {
                    self.overflow = true;
                    return;
                }
            };
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(bytes);

            // Spec: insert if this is an AddPlayer entry or the UUID is not
            // tracked yet (inserting an already-known UUID is idempotent).
            let already = self
                .tab_uuids
                .as_ref()
                .is_some_and(|set| set.contains(&uuid));
            if !already {
                let set = self.tab_uuids.get_or_insert_with(FxHashSet::default);
                if set.len() >= MAX_TRACKED_TAB_UUIDS {
                    self.overflow = true;
                    return;
                }
                set.insert(uuid);
            }

            if skip_player_info_entry_fields(&mut cur, mask).is_err() {
                self.overflow = true;
                return;
            }
        }
    }

    /// Emits synthetic cleanup packets removing every tracked tab-list entry
    /// (`PlayerInfoRemove`, chunked at 1024 UUIDs) and boss bar (`BossBar`
    /// action Remove), then resets the tracker. `compression` is the packet
    /// compression threshold (`None` = uncompressed framing).
    ///
    /// Packet IDs come from the protocol table when available so the frames
    /// match the client's version; bodies are produced by the RadCore packet
    /// types. Without a protocol table the RadCore (777) packet encoding is
    /// used as-is.
    pub fn emit_cleanup_packets(
        &mut self,
        out: &mut BytesMut,
        compression: Option<usize>,
    ) -> rad_core::error::Result<()> {
        let info_remove_id = self.ids.map(|ids| ids.play_cb_player_info_remove);
        let boss_bar_id = self.ids.map(|ids| ids.play_cb_boss_bar);

        if let Some(set) = &self.tab_uuids
            && !set.is_empty()
        {
            let uuids: Vec<Uuid> = set.iter().map(|bytes| Uuid::from_bytes(*bytes)).collect();
            for chunk in uuids.chunks(PLAYER_INFO_REMOVE_CHUNK) {
                encode_cleanup_packet(
                    &PlayerInfoRemove {
                        uuids: chunk.to_vec(),
                    },
                    info_remove_id,
                    out,
                    compression,
                )?;
            }
        }

        if let Some(set) = &self.bossbars
            && !set.is_empty()
        {
            let uuids: Vec<[u8; 16]> = set.iter().copied().collect();
            for bytes in uuids {
                encode_cleanup_packet(
                    &BossBar {
                        uuid: Uuid::from_bytes(bytes),
                        action: BossBarAction::Remove,
                    },
                    boss_bar_id,
                    out,
                    compression,
                )?;
            }
        }

        self.reset();
        Ok(())
    }
}

/// Encodes a cleanup packet. With an explicit per-version packet ID the body
/// is encoded via the RadCore packet type and framed under that ID;
/// otherwise the standard RadCore packet encoding (its own ID) is used.
fn encode_cleanup_packet<P: Packet>(
    packet: &P,
    explicit_id: Option<i32>,
    out: &mut BytesMut,
    compression: Option<usize>,
) -> rad_core::error::Result<()> {
    match explicit_id {
        Some(id) => {
            let mut body = BytesMut::new();
            packet.encode_body(&mut body)?;
            rad_core::codec::encode_frame_with_compression_level(id, &body, out, compression, None)
        }
        None => encode_packet_with_compression_level(packet, out, compression, None),
    }
}

/// Skips the per-entry fields of a `PlayerInfoUpdate` entry present under
/// `mask`, in wire order. Returns `Err(())` on any truncation/malformation.
fn skip_player_info_entry_fields(cur: &mut &[u8], mask: u8) -> Result<(), ()> {
    if mask & 0x01 != 0 {
        // AddPlayer: name, property count, then per property
        // name/value/has-signature[/signature].
        skip_string(cur)?;
        let prop_count = read_varint(cur)?;
        if prop_count < 0 {
            return Err(());
        }
        for _ in 0..prop_count {
            skip_string(cur)?;
            skip_string(cur)?;
            if read_bool(cur)? {
                skip_string(cur)?;
            }
        }
    }
    if mask & 0x02 != 0 {
        // InitializeChat: has-chat flag; when set session UUID (16B),
        // expiry (8B), public key and key signature byte-arrays.
        if read_bool(cur)? {
            skip_bytes(cur, 16)?;
            skip_bytes(cur, 8)?;
            skip_byte_array(cur)?;
            skip_byte_array(cur)?;
        }
    }
    if mask & 0x04 != 0 {
        // UpdateGameMode.
        skip_varint(cur)?;
    }
    if mask & 0x08 != 0 {
        // UpdateListed.
        read_u8(cur)?;
    }
    if mask & 0x10 != 0 {
        // UpdateLatency.
        skip_varint(cur)?;
    }
    if mask & 0x20 != 0 {
        // UpdateDisplayName: optional network NBT.
        if read_bool(cur)? {
            skip_network_nbt(cur, 0)?;
        }
    }
    if mask & 0x40 != 0 {
        // UpdateListPriority.
        skip_varint(cur)?;
    }
    if mask & 0x80 != 0 {
        // UpdateHat.
        read_u8(cur)?;
    }
    Ok(())
}

fn read_u8(cur: &mut &[u8]) -> Result<u8, ()> {
    let (&byte, rest) = cur.split_first().ok_or(())?;
    *cur = rest;
    Ok(byte)
}

fn read_bool(cur: &mut &[u8]) -> Result<bool, ()> {
    Ok(read_u8(cur)? != 0)
}

fn read_bytes<'a>(cur: &mut &'a [u8], len: usize) -> Result<&'a [u8], ()> {
    if cur.len() < len {
        return Err(());
    }
    let (bytes, rest) = cur.split_at(len);
    *cur = rest;
    Ok(bytes)
}

fn skip_bytes(cur: &mut &[u8], len: usize) -> Result<(), ()> {
    read_bytes(cur, len)?;
    Ok(())
}

fn read_varint(cur: &mut &[u8]) -> Result<i32, ()> {
    let mut result: i32 = 0;
    let mut shift: u32 = 0;
    loop {
        if shift >= 35 {
            return Err(());
        }
        let byte = read_u8(cur)?;
        result |= i32::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
    }
}

fn skip_varint(cur: &mut &[u8]) -> Result<(), ()> {
    read_varint(cur)?;
    Ok(())
}

/// Reads a VarInt length prefix (bounded by [`MAX_SKIP_LEN`]) and skips that
/// many bytes of string / byte-array content.
fn skip_len_prefixed(cur: &mut &[u8]) -> Result<(), ()> {
    let len = usize::try_from(read_varint(cur)?).map_err(|_| ())?;
    if len > MAX_SKIP_LEN {
        return Err(());
    }
    skip_bytes(cur, len)
}

fn skip_string(cur: &mut &[u8]) -> Result<(), ()> {
    skip_len_prefixed(cur)
}

fn skip_byte_array(cur: &mut &[u8]) -> Result<(), ()> {
    skip_len_prefixed(cur)
}

/// Reads a big-endian `u16` (classic NBT string/name length).
fn read_u16_be(cur: &mut &[u8]) -> Result<u16, ()> {
    let bytes = read_bytes(cur, 2)?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// Reads a big-endian `i32` (classic NBT array/list length).
fn read_i32_be(cur: &mut &[u8]) -> Result<i32, ()> {
    let bytes = read_bytes(cur, 4)?;
    Ok(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Skips a classic NBT string: big-endian `u16` length + bytes.
fn skip_nbt_string(cur: &mut &[u8]) -> Result<(), ()> {
    let len = usize::from(read_u16_be(cur)?);
    skip_bytes(cur, len)
}

/// Skips a classic NBT byte array: big-endian `i32` length (bounded by
/// [`MAX_SKIP_LEN`]) + bytes.
fn skip_nbt_byte_array(cur: &mut &[u8]) -> Result<(), ()> {
    let len = usize::try_from(read_i32_be(cur)?).map_err(|_| ())?;
    if len > MAX_SKIP_LEN {
        return Err(());
    }
    skip_bytes(cur, len)
}

/// Skips one network-NBT value: a root tag-type byte followed by its payload
/// (no root name). Per Java Edition network NBT only the root name is
/// omitted — inner lengths stay classic big-endian (`u16` strings, `i32`
/// array/list counts), matching `rad_core::nbt::encode_network_nbt`.
/// `0` (End) at the root consumes just the type byte. Nesting deeper than
/// [`MAX_NBT_DEPTH`] is rejected.
fn skip_network_nbt(cur: &mut &[u8], depth: u32) -> Result<(), ()> {
    let tag = read_u8(cur)?;
    if tag == 0 {
        return Ok(());
    }
    skip_nbt_payload(cur, tag, depth)
}

fn skip_nbt_payload(cur: &mut &[u8], tag: u8, depth: u32) -> Result<(), ()> {
    match tag {
        1 => skip_bytes(cur, 1),
        2 => skip_bytes(cur, 2),
        3 => skip_bytes(cur, 4),
        4 => skip_bytes(cur, 8),
        5 => skip_bytes(cur, 4),
        6 => skip_bytes(cur, 8),
        7 => skip_nbt_byte_array(cur),
        8 => skip_nbt_string(cur),
        9 => {
            if depth > MAX_NBT_DEPTH {
                return Err(());
            }
            let elem_type = read_u8(cur)?;
            let len = usize::try_from(read_i32_be(cur)?).map_err(|_| ())?;
            if len > MAX_SKIP_LEN {
                return Err(());
            }
            if len == 0 {
                return Ok(());
            }
            if !(1..=12).contains(&elem_type) {
                return Err(());
            }
            for _ in 0..len {
                skip_nbt_payload(cur, elem_type, depth + 1)?;
            }
            Ok(())
        }
        10 => {
            if depth > MAX_NBT_DEPTH {
                return Err(());
            }
            loop {
                let child = read_u8(cur)?;
                if child == 0 {
                    return Ok(());
                }
                if child > 12 {
                    return Err(());
                }
                skip_nbt_string(cur)?;
                skip_nbt_payload(cur, child, depth + 1)?;
            }
        }
        11 => {
            let len = usize::try_from(read_i32_be(cur)?).map_err(|_| ())?;
            let bytes = len.checked_mul(4).ok_or(())?;
            if bytes > MAX_SKIP_LEN {
                return Err(());
            }
            skip_bytes(cur, bytes)
        }
        12 => {
            let len = usize::try_from(read_i32_be(cur)?).map_err(|_| ())?;
            let bytes = len.checked_mul(8).ok_or(())?;
            if bytes > MAX_SKIP_LEN {
                return Err(());
            }
            skip_bytes(cur, bytes)
        }
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rad_core::codec::decode_frame;
    use std::collections::HashSet;

    fn test_ids() -> &'static ProtocolReconnectIds {
        ProtocolReconnectIds::for_version(rad_core::PROTOCOL_VERSION)
            .expect("protocol table must cover the current version")
    }

    fn new_tracker() -> PlayUiTracker {
        PlayUiTracker::new(true, Some(test_ids()))
    }

    fn uuid_of(fill: u8) -> [u8; 16] {
        [fill; 16]
    }

    fn write_varint(out: &mut Vec<u8>, mut value: i32) {
        loop {
            let mut byte = (value & 0x7F) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    fn write_string(out: &mut Vec<u8>, value: &str) {
        write_varint(out, value.len() as i32);
        out.extend_from_slice(value.as_bytes());
    }

    fn write_byte_array(out: &mut Vec<u8>, value: &[u8]) {
        write_varint(out, value.len() as i32);
        out.extend_from_slice(value);
    }

    /// Real Java network NBT (classic big-endian lengths, root name
    /// omitted) via RadCore's encoder: {"text": "Hi",
    /// "extra": ["a", "b"], "arr": [1, -2, 3],
    /// "nested": {"n": 7(int)}}.
    fn write_display_name_nbt(out: &mut Vec<u8>) {
        use rad_core::nbt::NbtTag;
        let tag = NbtTag::Compound(std::collections::BTreeMap::from([
            ("text".to_owned(), NbtTag::String("Hi".to_owned())),
            (
                "extra".to_owned(),
                NbtTag::List(vec![
                    NbtTag::String("a".to_owned()),
                    NbtTag::String("b".to_owned()),
                ]),
            ),
            ("arr".to_owned(), NbtTag::IntArray(vec![1, -2, 3])),
            (
                "nested".to_owned(),
                NbtTag::Compound(std::collections::BTreeMap::from([(
                    "n".to_owned(),
                    NbtTag::Int(7),
                )])),
            ),
        ]));
        rad_core::nbt::encode_network_nbt(&tag, &mut *out).expect("encode network NBT");
    }

    ///mask 0xFF PlayerInfoUpdate with `count` entries, exercising every
    /// per-entry action bit (chat signature present, NBT display name).
    fn player_info_update_all_mask(count: u8) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0xFF);
        write_varint(&mut out, i32::from(count));
        for i in 0..count {
            out.extend_from_slice(&uuid_of(i + 1));
            // 0x01 AddPlayer: name + one signed property.
            write_string(&mut out, &format!("P{i}"));
            write_varint(&mut out, 1);
            write_string(&mut out, "textures");
            write_string(&mut out, "abc");
            out.push(1); // has signature
            write_string(&mut out, "sig");
            // 0x02 InitializeChat: present, with key + signature.
            out.push(1);
            out.extend_from_slice(&[0xAAu8; 16]); // session
            out.extend_from_slice(&[0u8; 8]); // expires
            write_byte_array(&mut out, &[1, 2, 3, 4]); // public key
            write_byte_array(&mut out, &[5, 6, 7]); // key signature
            // 0x04 UpdateGameMode, 0x08 UpdateListed, 0x10 UpdateLatency.
            write_varint(&mut out, 1);
            out.push(1);
            write_varint(&mut out, 42);
            // 0x20 UpdateDisplayName with nested network NBT.
            out.push(1);
            write_display_name_nbt(&mut out);
            // 0x40 UpdateListPriority, 0x80 UpdateHat.
            write_varint(&mut out, 5);
            out.push(1);
        }
        out
    }

    #[test]
    fn player_info_update_all_mask_tracks_all_uuids() {
        let ids = test_ids();
        let mut tracker = new_tracker();
        tracker.observe_clientbound(
            ids.play_cb_player_info_update,
            &player_info_update_all_mask(3),
        );
        assert!(!tracker.overflow);
        assert_eq!(tracker.tab_count(), 3);
        for fill in 1..=3u8 {
            assert!(tracker.has_tab_uuid(&uuid_of(fill)), "missing {fill}");
        }
    }

    #[test]
    fn player_info_remove_untracks_uuid() {
        let ids = test_ids();
        let mut tracker = new_tracker();
        // mask 0x01 only: name + zero properties.
        let mut update = vec![0x01u8];
        write_varint(&mut update, 1);
        update.extend_from_slice(&uuid_of(9));
        write_string(&mut update, "Steve");
        write_varint(&mut update, 0);
        tracker.observe_clientbound(ids.play_cb_player_info_update, &update);
        assert!(tracker.has_tab_uuid(&uuid_of(9)));

        let mut remove = Vec::new();
        write_varint(&mut remove, 1);
        remove.extend_from_slice(&uuid_of(9));
        tracker.observe_clientbound(ids.play_cb_player_info_remove, &remove);
        assert!(!tracker.overflow);
        assert_eq!(tracker.tab_count(), 0);
        assert!(!tracker.has_tab_uuid(&uuid_of(9)));
    }

    #[test]
    fn boss_bar_add_update_remove_tracking() {
        let ids = test_ids();
        let mut tracker = new_tracker();
        let uuid = uuid_of(7);

        // Add (0) with junk tail: tracker must not parse past the action.
        let mut add = Vec::new();
        add.extend_from_slice(&uuid);
        write_varint(&mut add, 0);
        add.extend_from_slice(&[0xFF, 0xFF, 0xFF]);
        tracker.observe_clientbound(ids.play_cb_boss_bar, &add);
        assert!(!tracker.overflow);
        assert_eq!(tracker.bossbar_count(), 1);
        assert!(tracker.has_bossbar(&uuid));

        // UpdateHealth (2): no membership change.
        let mut health = Vec::new();
        health.extend_from_slice(&uuid);
        write_varint(&mut health, 2);
        health.extend_from_slice(&[0x3F, 0x80, 0x00, 0x00]);
        tracker.observe_clientbound(ids.play_cb_boss_bar, &health);
        assert_eq!(tracker.bossbar_count(), 1);

        // Remove (1).
        let mut remove = Vec::new();
        remove.extend_from_slice(&uuid);
        write_varint(&mut remove, 1);
        tracker.observe_clientbound(ids.play_cb_boss_bar, &remove);
        assert!(!tracker.overflow);
        assert_eq!(tracker.bossbar_count(), 0);
        assert!(!tracker.has_bossbar(&uuid));
    }

    #[test]
    fn emit_cleanup_packets_emits_and_clears_state() {
        let ids = test_ids();
        let mut tracker = new_tracker();
        tracker.observe_clientbound(
            ids.play_cb_player_info_update,
            &player_info_update_all_mask(2),
        );
        let boss_uuid = uuid_of(42);
        let mut add = Vec::new();
        add.extend_from_slice(&boss_uuid);
        write_varint(&mut add, 0);
        tracker.observe_clientbound(ids.play_cb_boss_bar, &add);
        assert_eq!(tracker.tab_count(), 2);
        assert_eq!(tracker.bossbar_count(), 1);

        let mut out = BytesMut::new();
        tracker.emit_cleanup_packets(&mut out, None).unwrap();
        assert!(!out.is_empty());
        assert_eq!(tracker.tab_count(), 0);
        assert_eq!(tracker.bossbar_count(), 0);
        assert!(!tracker.overflow);

        let removed: PlayerInfoRemove = decode_frame(&mut out, 4096)
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();
        let removed_set: HashSet<Uuid> = removed.uuids.into_iter().collect();
        assert_eq!(
            removed_set,
            HashSet::from([Uuid::from_bytes(uuid_of(1)), Uuid::from_bytes(uuid_of(2))])
        );

        let bar: BossBar = decode_frame(&mut out, 4096)
            .unwrap()
            .unwrap()
            .decode_as()
            .unwrap();
        assert_eq!(bar.uuid, Uuid::from_bytes(boss_uuid));
        assert_eq!(bar.action, BossBarAction::Remove);
        assert!(out.is_empty());
    }

    #[test]
    fn bossbar_overflow_beyond_max() {
        let ids = test_ids();
        let mut tracker = new_tracker();
        for i in 0..MAX_TRACKED_BOSSBARS {
            let mut packet = Vec::new();
            let mut uuid = [0u8; 16];
            uuid[0] = (i % 256) as u8;
            uuid[1] = (i / 256) as u8;
            packet.extend_from_slice(&uuid);
            write_varint(&mut packet, 0);
            tracker.observe_clientbound(ids.play_cb_boss_bar, &packet);
        }
        assert!(!tracker.overflow);
        assert_eq!(tracker.bossbar_count(), MAX_TRACKED_BOSSBARS);

        // One more distinct boss bar overflows; tracked set stays at the cap.
        let mut packet = Vec::new();
        packet.extend_from_slice(&uuid_of(0xEE));
        write_varint(&mut packet, 0);
        tracker.observe_clientbound(ids.play_cb_boss_bar, &packet);
        assert!(tracker.overflow);
        assert_eq!(tracker.bossbar_count(), MAX_TRACKED_BOSSBARS);
    }

    #[test]
    fn malformed_inputs_set_overflow_without_panicking() {
        let ids = test_ids();

        // Truncated display-name NBT: string declares 10 bytes, 2 present.
        let mut tracker = new_tracker();
        let mut out = vec![0x20u8]; // mask: UpdateDisplayName only
        write_varint(&mut out, 1);
        out.extend_from_slice(&uuid_of(3));
        out.push(1); // has display name
        out.push(10); // root Compound
        out.push(8); // "text": String
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(b"text");
        out.extend_from_slice(&10u16.to_be_bytes());
        out.extend_from_slice(b"ab"); // truncated
        tracker.observe_clientbound(ids.play_cb_player_info_update, &out);
        assert!(tracker.overflow);

        // Truncated PlayerInfoUpdate (mask 0xFF, entry cut short).
        let mut tracker = new_tracker();
        let mut out = vec![0xFFu8];
        write_varint(&mut out, 1);
        out.extend_from_slice(&uuid_of(4));
        out.push(5); // name length 5, no bytes follow
        tracker.observe_clientbound(ids.play_cb_player_info_update, &out);
        assert!(tracker.overflow);

        // Short BossBar body (uuid cut short).
        let mut tracker = new_tracker();
        tracker.observe_clientbound(ids.play_cb_boss_bar, &[0u8; 10]);
        assert!(tracker.overflow);
    }

    #[test]
    fn disabled_tracker_is_inert() {
        let ids = test_ids();
        let mut tracker = PlayUiTracker::disabled();
        assert!(!tracker.is_enabled());
        tracker.observe_clientbound(
            ids.play_cb_player_info_update,
            &player_info_update_all_mask(2),
        );
        assert_eq!(tracker.tab_count(), 0);
        let mut out = BytesMut::new();
        tracker.emit_cleanup_packets(&mut out, None).unwrap();
        assert!(out.is_empty());
    }
}
