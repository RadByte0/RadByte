//! Zero-copy Minecraft packet framing, compression, and encoding helpers.
//!
//! ## Uncompressed Wire Format
//! ```text
//! +------------------------+--------------------+------------------------+
//! | Length (VarInt)        | Packet ID (VarInt) | Payload (Bytes)        |
//! +------------------------+--------------------+------------------------+
//! ```
//!
//! ## Compressed Wire Format (after `SetCompression`)
//! ```text
//! +------------------------+------------------------+----------------------------+
//! | Packet Length (VarInt) | Data Length (VarInt)   | Compressed/Raw (ID+Body)   |
//! +------------------------+------------------------+----------------------------+
//! ```
//! If `Data Length == 0`, the remaining bytes are uncompressed `(Packet ID + Payload)`.
//! Otherwise `Data Length` is the expected uncompressed length of the zlib stream.

use std::io::{Read, Write};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use crate::error::{Error, Result};
use crate::packet::Packet;
use crate::types::{Decode, Encode, VarInt};

/// Default maximum allowed packet frame size (2 MiB).
pub const DEFAULT_MAX_PACKET_SIZE: usize = 2 * 1024 * 1024;

/// Default maximum allowed uncompressed payload size (8 MiB, zip-bomb protection).
pub const DEFAULT_MAX_UNCOMPRESSED_SIZE: usize = 8 * 1024 * 1024;

/// Configuration for Minecraft `zlib` packet compression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressionConfig {
    /// Minimum uncompressed `(Packet ID + Payload)` size in bytes to trigger zlib compression.
    pub threshold: usize,
    /// Maximum allowed uncompressed payload size (protects against zip-bombs).
    pub max_uncompressed_size: usize,
}

impl CompressionConfig {
    /// Creates a new [`CompressionConfig`] with the given `threshold` and default max uncompressed size.
    #[must_use]
    pub const fn new(threshold: usize) -> Self {
        Self {
            threshold,
            max_uncompressed_size: DEFAULT_MAX_UNCOMPRESSED_SIZE,
        }
    }
}

/// A zero-copy decoded packet frame containing its `id` and raw `payload`.
///
/// `payload` is an immutable [`Bytes`] slice backed by the original receive buffer
/// (or the decompressed buffer when compression is active).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPacket {
    /// The decoded packet ID.
    pub id: i32,
    /// The remaining packet payload bytes after the packet ID.
    pub payload: Bytes,
}

impl RawPacket {
    /// Decodes a strongly-typed [`Packet`] from this raw frame's payload.
    ///
    /// Returns [`Error::InvalidPacket`] if the raw packet ID does not match `P::ID`
    /// or if unread trailing bytes remain after decoding the body.
    pub fn decode_as<P: Packet>(&self) -> Result<P> {
        if self.id != P::ID {
            return Err(Error::InvalidPacket(format!(
                "packet ID mismatch: expected {:#04x}, got {:#04x}",
                P::ID,
                self.id
            )));
        }
        let mut cursor = self.payload.clone();
        let packet = P::decode_body(&mut cursor)?;
        if cursor.has_remaining() {
            return Err(Error::InvalidPacket(format!(
                "packet {:#04x} has {} trailing unread byte(s)",
                P::ID,
                cursor.remaining()
            )));
        }
        Ok(packet)
    }
}

/// Attempts to decode one complete uncompressed packet frame from `src`.
///
/// Shorthand for [`decode_frame_with_compression(src, max_packet_size, None)`](decode_frame_with_compression).
pub fn decode_frame(src: &mut BytesMut, max_packet_size: usize) -> Result<Option<RawPacket>> {
    decode_frame_with_compression(src, max_packet_size, None)
}

/// Attempts to decode one complete packet frame from `src`, optionally handling `zlib` compression.
///
/// - Returns `Ok(None)` if `src` does not yet contain a complete frame (without consuming `src`).
/// - Returns `Ok(Some(RawPacket))` and advances `src` past the frame when a full packet is present.
/// - Returns `Err(...)` on malformed headers, oversized frames, or zip-bomb payloads.
pub fn decode_frame_with_compression(
    src: &mut BytesMut,
    max_packet_size: usize,
    compression: Option<CompressionConfig>,
) -> Result<Option<RawPacket>> {
    let mut peek = &src[..];

    let frame_len = match VarInt::decode(&mut peek) {
        Ok(v) => v.0,
        Err(Error::UnexpectedEof { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };

    if frame_len <= 0 || (frame_len as usize) > max_packet_size {
        return Err(Error::InvalidPacketLength {
            length: frame_len,
            max: max_packet_size,
        });
    }

    let frame_len = frame_len as usize;
    let header_len = src.len() - peek.len();

    if peek.len() < frame_len {
        return Ok(None);
    }

    // Consume header + frame from `src` without copying payload bytes.
    src.advance(header_len);
    let frame_bytes = src.split_to(frame_len).freeze();
    decode_frame_body(frame_bytes, compression).map(Some)
}

/// Decodes a single complete raw frame slice (including leading length VarInt) without consuming
/// a `BytesMut`, applying bounded zlib decompression if `compression` is enabled.
///
/// This copies the frame body once (`Bytes::copy_from_slice`): callers
/// (e.g. the proxy's inspected-packet path) need an owned [`Bytes`]
/// that stays valid after the receive buffer is advanced/reused, so a
/// zero-copy borrow of `raw_frame` cannot satisfy them.
pub fn decode_raw_frame_slice(
    raw_frame: &[u8],
    max_packet_size: usize,
    compression: Option<CompressionConfig>,
) -> Result<RawPacket> {
    let mut peek = raw_frame;
    let frame_len = VarInt::decode(&mut peek)?.0;
    if frame_len <= 0 || (frame_len as usize) > max_packet_size {
        return Err(Error::InvalidPacketLength {
            length: frame_len,
            max: max_packet_size,
        });
    }
    let frame_len = frame_len as usize;
    if peek.len() < frame_len {
        return Err(Error::UnexpectedEof {
            needed: frame_len - peek.len(),
        });
    }
    let frame_bytes = Bytes::copy_from_slice(&peek[..frame_len]);
    decode_frame_body(frame_bytes, compression)
}

/// Peeks the packet ID of a complete raw frame without copying or fully
/// decompressing it: for compressed frames only the first bytes of the
/// zlib stream (enough for the ID VarInt) are inflated. Returns `None`
/// when the ID cannot be read — callers should fall back to full decode,
/// which surfaces the precise error. Note: a readable ID does NOT prove
/// full frame validity (compressed checksum/output-length checks are
/// skipped); raw-forwarding callers accept that malformed frames with a
/// readable ID pass through for the endpoint to reject. Used by proxies
/// to decide whether a frame needs inspection at all before paying
/// decode costs.
pub fn peek_raw_frame_id(raw_frame: &[u8], compression: Option<CompressionConfig>) -> Option<i32> {
    // `max_prefix == 0`: the scratch stays empty (no allocation) and
    // compressed frames inflate into a 5-byte stack buffer only.
    let mut scratch = Vec::new();
    peek_raw_frame_prefix_into(raw_frame, compression, 0, &mut scratch)
}

/// Peeks the packet ID plus up to `max_prefix` payload bytes of a complete
/// raw frame, inflating only that prefix for compressed frames. Returns
/// `None` when the ID (or the requested prefix source) cannot be read;
/// callers fall back to full decode. The returned payload prefix may be
/// shorter than the full payload (or empty when `max_prefix == 0`).
///
/// This allocating convenience wrapper delegates to
/// [`peek_raw_frame_prefix_into`]; hot paths should reuse a scratch
/// buffer instead of paying an allocation per frame.
pub fn peek_raw_frame_prefix(
    raw_frame: &[u8],
    compression: Option<CompressionConfig>,
    max_prefix: usize,
) -> Option<(i32, Vec<u8>)> {
    let mut prefix = Vec::new();
    let id = peek_raw_frame_prefix_into(raw_frame, compression, max_prefix, &mut prefix)?;
    Some((id, prefix))
}

/// Combined single-pass peek: decodes the packet ID and up to
/// `max_prefix` payload bytes of a complete raw frame in one inflate
/// (replacing a `peek_raw_frame_id` + `peek_raw_frame_prefix` pair,
/// which inflated the zlib prefix twice for inspected frames).
///
/// On `Some(id)`, `out` (cleared first) holds the payload prefix that
/// follows the ID VarInt — at most `max_prefix` bytes, possibly fewer
/// for short payloads (empty when `max_prefix == 0`). On `None` the
/// contents of `out` are unspecified. Passing a retained scratch
/// `Vec` across frames reuses its allocation: capacity grows to the
/// largest prefix ever requested and is then kept. For compressed
/// frames with `max_prefix == 0` only the ID VarInt (<= 5 bytes) is
/// inflated into a stack buffer and `out` is left empty.
pub fn peek_raw_frame_prefix_into(
    raw_frame: &[u8],
    compression: Option<CompressionConfig>,
    max_prefix: usize,
    out: &mut Vec<u8>,
) -> Option<i32> {
    let mut peek = raw_frame;
    let frame_len = VarInt::decode(&mut peek).ok()?.0;
    if frame_len <= 0 || peek.len() < frame_len as usize {
        out.clear();
        return None;
    }
    let frame_len = frame_len as usize;
    let Some(comp) = compression else {
        let mut id_slice = &peek[..frame_len];
        let id = VarInt::decode(&mut id_slice).ok()?.0;
        out.clear();
        let take = max_prefix.min(id_slice.len());
        out.extend_from_slice(&id_slice[..take]);
        return Some(id);
    };
    let before_data_len = peek.len();
    let data_len = VarInt::decode(&mut peek).ok()?.0;
    if data_len < 0 {
        out.clear();
        return None;
    }
    if data_len == 0 {
        let data_len_bytes = before_data_len - peek.len();
        let content_len = frame_len.saturating_sub(data_len_bytes);
        let mut id_slice = &peek[..content_len.min(peek.len())];
        let id_result = VarInt::decode(&mut id_slice).ok();
        out.clear();
        let id = id_result?.0;
        let take = max_prefix.min(id_slice.len());
        out.extend_from_slice(&id_slice[..take]);
        return Some(id);
    }
    if (data_len as usize) > comp.max_uncompressed_size {
        out.clear();
        return None;
    }
    // Bound the decoder to this frame's compressed bytes: `content_len`
    // is derived from the claimed `frame_len`, so the decoder must never
    // read past the frame into any following frames buffered after it,
    // and the slice is clamped to what `peek` actually holds so a bogus
    // claimed length can never panic on slicing.
    let data_len_bytes = before_data_len - peek.len();
    let content_len = frame_len.saturating_sub(data_len_bytes);
    let decoder_input = &peek[..content_len.min(peek.len())];
    let mut decoder = ZlibDecoder::new(decoder_input);
    if max_prefix == 0 {
        // ID-only peek: a VarInt is at most 5 bytes, so a stack buffer
        // suffices and `out` (possibly a fresh empty Vec) never allocates.
        let mut buf = [0u8; VarInt::MAX_BYTES];
        let mut filled = 0usize;
        while filled < buf.len() {
            match decoder.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(_) => {
                    out.clear();
                    return None;
                }
            }
        }
        let mut id_slice: &[u8] = &buf[..filled];
        let id_result = VarInt::decode(&mut id_slice).ok();
        out.clear();
        return Some(id_result?.0);
    }
    let want = VarInt::MAX_BYTES.saturating_add(max_prefix);
    out.clear();
    if out.capacity() < want {
        out.reserve(want - out.len());
    }
    let mut chunk = [0u8; 256];
    while out.len() < want {
        match decoder.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let take = (want - out.len()).min(n);
                out.extend_from_slice(&chunk[..take]);
                if take < n {
                    break;
                }
            }
            Err(_) => {
                out.clear();
                return None;
            }
        }
    }
    let mut id_slice: &[u8] = &out[..];
    let id = VarInt::decode(&mut id_slice).ok()?.0;
    let id_len = out.len() - id_slice.len();
    let prefix_len = max_prefix.min(id_slice.len());
    out.copy_within(id_len..id_len + prefix_len, 0);
    out.truncate(prefix_len);
    Some(id)
}

/// Reusable raw-frame peeker with a persistent zlib inflate state.
///
/// The free [`peek_raw_frame_id`] / [`peek_raw_frame_prefix`] helpers build
/// a fresh [`ZlibDecoder`] per call. `FramePeeker` instead keeps one
/// [`flate2::Decompress`] alive and resets it for each frame, so hot paths
/// (proxies peeking every frame) reuse the inflate state and the caller's
/// `out` buffer across frames.
pub struct FramePeeker {
    decompress: flate2::Decompress,
}

impl FramePeeker {
    /// Creates a peeker with a fresh zlib inflate state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            decompress: flate2::Decompress::new(true),
        }
    }

    /// Peeks the packet ID of `frame` (a complete raw frame including its
    /// length VarInt) and, when `need_prefix(id)` is non-zero, the first
    /// payload bytes after the ID.
    ///
    /// Compressed frames are inflated only as far as needed: the ID VarInt
    /// first (at most 5 bytes), then the requested payload prefix. `out` is
    /// cleared first and receives at most `need_prefix(id)` payload bytes
    /// (fewer at end of stream). Returns `None` when the ID cannot be read;
    /// callers should fall back to full decode for the precise error. As
    /// with the free peek helpers, a readable ID does not prove the whole
    /// frame (checksum, output length) is valid.
    pub fn peek_id_and_prefix(
        &mut self,
        frame: &[u8],
        compression: Option<CompressionConfig>,
        need_prefix: impl FnOnce(i32) -> usize,
        out: &mut Vec<u8>,
    ) -> Option<i32> {
        out.clear();
        let mut peek = frame;
        let frame_len = VarInt::decode(&mut peek).ok()?.0;
        if frame_len <= 0 || peek.len() < frame_len as usize {
            return None;
        }
        let frame_len = frame_len as usize;
        let Some(comp) = compression else {
            return peek_plain_payload(&peek[..frame_len], need_prefix, out);
        };
        let before_data_len = peek.len();
        let data_len = VarInt::decode(&mut peek).ok()?.0;
        if data_len < 0 {
            return None;
        }
        let data_len_bytes = before_data_len - peek.len();
        // Clamp to this frame's bytes so the inflater never reads into a
        // following frame buffered after it.
        let content_len = frame_len.saturating_sub(data_len_bytes).min(peek.len());
        if data_len == 0 {
            return peek_plain_payload(&peek[..content_len], need_prefix, out);
        }
        let data_len = data_len as usize;
        if data_len > comp.max_uncompressed_size {
            return None;
        }
        self.peek_compressed(&peek[..content_len], data_len, need_prefix, out)
    }

    fn peek_compressed(
        &mut self,
        input: &[u8],
        data_len: usize,
        need_prefix: impl FnOnce(i32) -> usize,
        out: &mut Vec<u8>,
    ) -> Option<i32> {
        use flate2::{FlushDecompress, Status};

        self.decompress.reset(true);

        // Stage 1: inflate just enough for the packet ID VarInt.
        let mut head = [0u8; VarInt::MAX_BYTES];
        let mut head_len = 0usize;
        let mut consumed = 0usize;
        loop {
            let status = self
                .decompress
                .decompress(
                    &input[consumed..],
                    &mut head[head_len..],
                    FlushDecompress::Sync,
                )
                .ok()?;
            let next_consumed = self.decompress.total_in() as usize;
            let next_head_len = (self.decompress.total_out() as usize).min(head.len());
            let progressed = next_consumed > consumed || next_head_len > head_len;
            consumed = next_consumed;
            head_len = next_head_len;
            if head_len == head.len() || status == Status::StreamEnd || !progressed {
                break;
            }
        }

        let mut id_slice: &[u8] = &head[..head_len];
        let id = VarInt::decode(&mut id_slice).ok()?.0;
        let id_len = head_len - id_slice.len();
        let prefix_len = need_prefix(id);
        if prefix_len == 0 {
            return Some(id);
        }
        // Never inflate more than the frame claims to contain.
        let prefix_len = prefix_len.min(data_len.saturating_sub(id_len));

        // Bytes already inflated past the ID belong to the prefix.
        let carry = &head[id_len..head_len];
        let take = carry.len().min(prefix_len);
        out.extend_from_slice(&carry[..take]);

        // Stage 2: continue inflating until the prefix is complete or EOF.
        let mut produced = head_len;
        while out.len() < prefix_len {
            let mut chunk = [0u8; 256];
            let want = (prefix_len - out.len()).min(chunk.len());
            let status = self
                .decompress
                .decompress(
                    &input[consumed..],
                    &mut chunk[..want],
                    FlushDecompress::Sync,
                )
                .ok()?;
            let next_consumed = self.decompress.total_in() as usize;
            let next_produced = self.decompress.total_out() as usize;
            let written = next_produced.saturating_sub(produced).min(want);
            produced = next_produced;
            out.extend_from_slice(&chunk[..written]);
            let progressed = next_consumed > consumed || written > 0;
            consumed = next_consumed;
            if status == Status::StreamEnd || !progressed {
                break;
            }
        }
        Some(id)
    }
}

impl Default for FramePeeker {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared plain-payload peek: decode the ID VarInt, then copy the requested
/// prefix (bounded by the payload actually present).
fn peek_plain_payload(
    payload: &[u8],
    need_prefix: impl FnOnce(i32) -> usize,
    out: &mut Vec<u8>,
) -> Option<i32> {
    let mut payload = payload;
    let id = VarInt::decode(&mut payload).ok()?.0;
    let prefix_len = need_prefix(id);
    if prefix_len > 0 {
        out.extend_from_slice(&payload[..prefix_len.min(payload.len())]);
    }
    Some(id)
}

fn decode_frame_body(
    mut frame_bytes: Bytes,
    compression: Option<CompressionConfig>,
) -> Result<RawPacket> {
    let Some(comp) = compression else {
        let packet_id = VarInt::decode(&mut frame_bytes)?.0;
        return Ok(RawPacket {
            id: packet_id,
            payload: frame_bytes,
        });
    };

    // Compressed framing: Data Length (VarInt) precedes (Packet ID + Payload).
    let data_len = VarInt::decode(&mut frame_bytes)?.0;
    if data_len < 0 {
        return Err(Error::Compression(format!(
            "negative uncompressed length: {data_len}"
        )));
    }

    if data_len == 0 {
        let packet_id = VarInt::decode(&mut frame_bytes)?.0;
        return Ok(RawPacket {
            id: packet_id,
            payload: frame_bytes,
        });
    }

    let expected_len = data_len as usize;
    if expected_len > comp.max_uncompressed_size {
        return Err(Error::Compression(format!(
            "uncompressed length {expected_len} exceeds limit {}",
            comp.max_uncompressed_size
        )));
    }
    if expected_len < comp.threshold {
        return Err(Error::Compression(format!(
            "compressed packet size {expected_len} is below threshold {}",
            comp.threshold
        )));
    }

    let mut decoder = ZlibDecoder::new(&frame_bytes[..]).take((expected_len + 1) as u64);
    // The declared length is attacker-controlled and only checked against
    // `max_uncompressed_size` above; never preallocate all of it up front.
    // The buffer grows on demand while decompressing (bounded by the
    // `take(expected_len + 1)` above), so a small frame claiming a huge
    // length cannot force a huge allocation.
    let mut decompressed = BytesMut::with_capacity(expected_len.min(16 * 1024));
    let mut chunk = [0u8; 4096];

    loop {
        let read = decoder
            .read(&mut chunk)
            .map_err(|e| Error::Compression(e.to_string()))?;
        if read == 0 {
            break;
        }
        decompressed.extend_from_slice(&chunk[..read]);
        if decompressed.len() > expected_len {
            return Err(Error::Compression(
                "decompressed stream exceeded declared Data Length".into(),
            ));
        }
    }

    if decompressed.len() != expected_len {
        return Err(Error::Compression(format!(
            "decompressed length {} != declared {expected_len}",
            decompressed.len()
        )));
    }

    let mut frozen = decompressed.freeze();
    let packet_id = VarInt::decode(&mut frozen)?.0;
    Ok(RawPacket {
        id: packet_id,
        payload: frozen,
    })
}

/// Encodes an uncompressed raw packet ID and payload into `dst`.
pub fn encode_frame(packet_id: i32, payload: &[u8], dst: &mut BytesMut) -> Result<()> {
    encode_frame_with_compression(packet_id, payload, dst, None)
}

/// Encodes a raw packet ID and payload into `dst`, optionally compressing with `zlib`
/// when `compression_threshold` is `Some(threshold)` and the uncompressed size meets it.
pub fn encode_frame_with_compression(
    packet_id: i32,
    payload: &[u8],
    dst: &mut BytesMut,
    compression_threshold: Option<usize>,
) -> Result<()> {
    encode_frame_with_compression_level(packet_id, payload, dst, compression_threshold, None)
}

/// Encodes a raw packet ID and payload into `dst`, optionally compressing with `zlib`
/// using the specified compression level (`0..=9`, or `None` for fast default).
pub fn encode_frame_with_compression_level(
    packet_id: i32,
    payload: &[u8],
    dst: &mut BytesMut,
    compression_threshold: Option<usize>,
    compression_level: Option<u32>,
) -> Result<()> {
    let id = VarInt(packet_id);
    let uncompressed_len = id.encoded_size() + payload.len();

    let Some(threshold) = compression_threshold else {
        let total_len_i32 =
            i32::try_from(uncompressed_len).map_err(|_| Error::InvalidPacketLength {
                length: i32::MAX,
                max: DEFAULT_MAX_PACKET_SIZE,
            })?;
        let prefix_len = VarInt(total_len_i32).encoded_size();
        dst.reserve(prefix_len + uncompressed_len);
        VarInt(total_len_i32).encode(dst)?;
        id.encode(dst)?;
        dst.put_slice(payload);
        return Ok(());
    };

    if uncompressed_len < threshold {
        // Data Length = 0 (uncompressed inside compressed framing).
        let data_len = VarInt(0);
        let frame_len = data_len.encoded_size() + uncompressed_len;
        let frame_len_i32 = i32::try_from(frame_len).map_err(|_| Error::InvalidPacketLength {
            length: i32::MAX,
            max: DEFAULT_MAX_PACKET_SIZE,
        })?;
        dst.reserve(VarInt(frame_len_i32).encoded_size() + frame_len);
        VarInt(frame_len_i32).encode(dst)?;
        data_len.encode(dst)?;
        id.encode(dst)?;
        dst.put_slice(payload);
        return Ok(());
    }

    let data_len_i32 = i32::try_from(uncompressed_len).map_err(|_| Error::InvalidPacketLength {
        length: i32::MAX,
        max: DEFAULT_MAX_PACKET_SIZE,
    })?;

    let comp = compression_level.map_or_else(Compression::fast, |l| Compression::new(l.min(9)));
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(uncompressed_len), comp);
    let mut id_buf = [0u8; VarInt::MAX_BYTES];
    let mut id_slice = &mut id_buf[..];
    id.encode(&mut id_slice)?;
    let id_len = id.encoded_size();

    encoder
        .write_all(&id_buf[..id_len])
        .map_err(|e| Error::Compression(e.to_string()))?;
    encoder
        .write_all(payload)
        .map_err(|e| Error::Compression(e.to_string()))?;
    let compressed = encoder
        .finish()
        .map_err(|e| Error::Compression(e.to_string()))?;

    let data_len = VarInt(data_len_i32);
    let frame_len = data_len.encoded_size() + compressed.len();
    let frame_len_i32 = i32::try_from(frame_len).map_err(|_| Error::InvalidPacketLength {
        length: i32::MAX,
        max: DEFAULT_MAX_PACKET_SIZE,
    })?;

    dst.reserve(VarInt(frame_len_i32).encoded_size() + frame_len);
    VarInt(frame_len_i32).encode(dst)?;
    data_len.encode(dst)?;
    dst.put_slice(&compressed);
    Ok(())
}

/// Encodes a strongly-typed [`Packet`] into `dst` (uncompressed).
pub fn encode_packet<P: Packet>(packet: &P, dst: &mut BytesMut) -> Result<()> {
    encode_packet_with_compression(packet, dst, None)
}

/// Encodes a strongly-typed [`Packet`] into `dst` with optional `zlib` compression.
pub fn encode_packet_with_compression<P: Packet>(
    packet: &P,
    dst: &mut BytesMut,
    compression_threshold: Option<usize>,
) -> Result<()> {
    encode_packet_with_compression_level(packet, dst, compression_threshold, None)
}

/// `BufMut` sink that streams a packet body (packet-ID VarInt first,
/// then the encoded body) either into a small bounded pre-threshold
/// buffer or — once the running uncompressed length proves the
/// compression threshold is met — directly into a
/// `ZlibEncoder<Vec<u8>>`.
///
/// This removes the intermediate body `BytesMut` that
/// `encode_packet_with_compression_level` used to allocate and copy
/// from before compression (body -> temp -> compressor -> `dst`):
/// large packets now go body -> compressor -> `dst` (one copy of the
/// compressed bytes into `dst` remains, unavoidable because the
/// length prefixes must precede the compressed stream whose length is
/// only known after compression finishes). Packets that never reach
/// the threshold keep the old shape (body in the buffer -> `dst`),
/// which needs no compressor at all.
struct PacketCompressionWriter {
    threshold: usize,
    level: Compression,
    /// Total uncompressed bytes seen (ID VarInt + body).
    total: usize,
    /// Pre-threshold bytes. Invariant while `encoder.is_none()`:
    /// `buffered.len() == total`. Drained (and its allocation recycled
    /// as `scratch`) when the encoder is created.
    buffered: Vec<u8>,
    encoder: Option<ZlibEncoder<Vec<u8>>>,
    /// `chunk_mut` staging once spilled to the encoder (`len` stays 0;
    /// callers write into spare capacity and `advance_mut` commits).
    scratch: Vec<u8>,
}

/// Minimum spare capacity `chunk_mut` guarantees, so scalar
/// `put_*` defaults and small manual `chunk_mut` users always fit.
const COMPRESSOR_CHUNK_MIN: usize = 512;

enum PacketCompressionFinish {
    /// `(compressed bytes, uncompressed length incl. ID VarInt)`.
    Compressed(Vec<u8>, usize),
    /// ID VarInt + body, total length below the threshold.
    Plain(Vec<u8>),
}

impl PacketCompressionWriter {
    fn new(threshold: usize, level: Compression) -> Self {
        Self {
            threshold,
            level,
            total: 0,
            // Bounded by the threshold: once full the writer spills to
            // the encoder, so this allocation never grows past it
            // (capped here to avoid preallocating a huge threshold).
            buffered: Vec::with_capacity(threshold.min(256)),
            encoder: None,
            scratch: Vec::new(),
        }
    }

    /// Creates the zlib encoder, feeding it the buffered prefix plus
    /// `src` (the slice that crossed the threshold, written straight
    /// to the encoder instead of via `buffered`).
    fn spill_with(&mut self, src: &[u8]) {
        debug_assert!(self.encoder.is_none());
        let capacity = self.buffered.len() + src.len();
        let mut encoder = ZlibEncoder::new(Vec::with_capacity(capacity), self.level);
        // Writing to a `Vec<u8>`-backed encoder cannot fail short of OOM.
        encoder
            .write_all(&self.buffered)
            .expect("zlib encoder over Vec<u8> must not fail");
        encoder
            .write_all(src)
            .expect("zlib encoder over Vec<u8> must not fail");
        self.buffered.clear();
        // Recycle the (threshold-bounded) allocation as scratch space
        // instead of freeing it and allocating a new staging buffer.
        self.scratch = std::mem::take(&mut self.buffered);
        self.encoder = Some(encoder);
    }

    fn write_direct(&mut self, src: &[u8]) {
        self.total = self.total.saturating_add(src.len());
        if let Some(encoder) = &mut self.encoder {
            encoder
                .write_all(src)
                .expect("zlib encoder over Vec<u8> must not fail");
            return;
        }
        if self.total < self.threshold {
            self.buffered.extend_from_slice(src);
        } else {
            self.spill_with(src);
        }
    }

    fn finish(mut self) -> Result<PacketCompressionFinish> {
        match self.encoder.take() {
            Some(encoder) => {
                let compressed = encoder
                    .finish()
                    .map_err(|e| Error::Compression(e.to_string()))?;
                Ok(PacketCompressionFinish::Compressed(compressed, self.total))
            }
            None => Ok(PacketCompressionFinish::Plain(self.buffered)),
        }
    }
}

// SAFETY: `advance_mut(cnt)` is only called with `cnt` bounded by the
// spare capacity handed out by `chunk_mut`, and both `put_slice` and
// the scalar `put_*` overrides commit exactly the bytes they were
// given — the invariants `BufMut` requires (no uninitialized or
// doubly-committed bytes becoming part of the stream).
unsafe impl BufMut for PacketCompressionWriter {
    fn remaining_mut(&self) -> usize {
        // This writer is effectively unbounded in both phases: bytes go
        // to a growable `Vec` before the spill and to a
        // `ZlibEncoder<Vec<u8>>` after it, so reporting `usize::MAX`
        // is honest. `chunk_mut` may still hand out a shorter slice
        // (at least `COMPRESSOR_CHUNK_MIN` bytes, grown on demand),
        // which the `BufMut` contract explicitly permits. Returning a
        // small spare-capacity figure after the spill would break the
        // trait-default `put`/`put_bytes`, which panic when
        // `remaining_mut() < requested` even though they loop over
        // `chunk_mut`; with `MAX` they pass that check and commit one
        // `chunk_mut`-sized piece at a time via `advance_mut`, which
        // is only ever called (per its safety contract) with the
        // initialized prefix of the slice `chunk_mut` last returned.
        // The direct `put_slice`/scalar `put_*` overrides below bypass
        // `chunk_mut` entirely and are unaffected either way.
        usize::MAX
    }

    fn chunk_mut(&mut self) -> &mut bytes::buf::UninitSlice {
        // The returned slice covers only the spare-capacity region of
        // the backing Vec; `advance_mut(cnt)` is the only way those
        // bytes become part of the logical stream. The store is grown
        // first so the slice is at least `COMPRESSOR_CHUNK_MIN` long.
        if self.encoder.is_some() {
            if self.scratch.capacity() - self.scratch.len() < COMPRESSOR_CHUNK_MIN {
                self.scratch.reserve(COMPRESSOR_CHUNK_MIN);
            }
            self.scratch.spare_capacity_mut().into()
        } else {
            if self.buffered.capacity() - self.buffered.len() < COMPRESSOR_CHUNK_MIN {
                self.buffered.reserve(COMPRESSOR_CHUNK_MIN);
            }
            self.buffered.spare_capacity_mut().into()
        }
    }

    unsafe fn advance_mut(&mut self, cnt: usize) {
        if self.encoder.is_some() {
            assert!(
                cnt <= self.scratch.capacity() - self.scratch.len(),
                "advance_mut exceeds chunk_mut spare capacity"
            );
            let mut encoder = self.encoder.take().expect("encoder checked above");
            {
                let spare = self.scratch.spare_capacity_mut();
                debug_assert!(cnt <= spare.len());
                // SAFETY: `cnt <= spare.len()` was just asserted. Per
                // the `BufMut` safety contract the caller initialized
                // the first `cnt` bytes handed out by `chunk_mut`
                // (exactly this spare region) before calling
                // `advance_mut`. The reference is formed over only
                // those `cnt` initialized bytes — never over the whole
                // spare capacity, whose tail past `cnt` is still
                // uninitialized and must not be referenced as `u8`.
                // `MaybeUninit<u8>` and `u8` share alignment, and the
                // borrow ends before `scratch` is handed out again.
                let committed =
                    unsafe { &*std::ptr::slice_from_raw_parts(spare.as_ptr().cast::<u8>(), cnt) };
                encoder
                    .write_all(committed)
                    .expect("zlib encoder over Vec<u8> must not fail");
            }
            self.encoder = Some(encoder);
            self.total = self.total.saturating_add(cnt);
            return;
        }
        assert!(
            cnt <= self.buffered.capacity() - self.buffered.len(),
            "advance_mut exceeds chunk_mut spare capacity"
        );
        // SAFETY: `cnt` bounded by spare capacity above; the caller
        // filled those bytes via `chunk_mut`.
        let new_len = self.buffered.len() + cnt;
        unsafe { self.buffered.set_len(new_len) };
        self.total = new_len;
        if self.total >= self.threshold {
            self.spill_with(&[]);
        }
    }

    fn put_slice(&mut self, src: &[u8]) {
        self.write_direct(src);
    }

    fn put_u8(&mut self, v: u8) {
        self.write_direct(&[v]);
    }

    fn put_u16(&mut self, v: u16) {
        self.write_direct(&v.to_be_bytes());
    }

    fn put_u32(&mut self, v: u32) {
        self.write_direct(&v.to_be_bytes());
    }

    fn put_u64(&mut self, v: u64) {
        self.write_direct(&v.to_be_bytes());
    }

    fn put_i8(&mut self, v: i8) {
        self.write_direct(&v.to_be_bytes());
    }

    fn put_i16(&mut self, v: i16) {
        self.write_direct(&v.to_be_bytes());
    }

    fn put_i32(&mut self, v: i32) {
        self.write_direct(&v.to_be_bytes());
    }

    fn put_i64(&mut self, v: i64) {
        self.write_direct(&v.to_be_bytes());
    }

    fn put_f32(&mut self, v: f32) {
        self.write_direct(&v.to_be_bytes());
    }

    fn put_f64(&mut self, v: f64) {
        self.write_direct(&v.to_be_bytes());
    }
}

/// Encodes a strongly-typed [`Packet`] into `dst` with optional `zlib`
/// compression at an explicit level (`None` = fast default).
pub fn encode_packet_with_compression_level<P: Packet>(
    packet: &P,
    dst: &mut BytesMut,
    compression_threshold: Option<usize>,
    compression_level: Option<u32>,
) -> Result<()> {
    let Some(threshold) = compression_threshold else {
        // No compression configured: the frame length prefix must
        // precede the body, so the body is encoded into a temp buffer
        // first (one copy into `dst`, inherent to length-prefixed
        // framing) and then framed directly.
        let mut body = BytesMut::new();
        packet.encode_body(&mut body)?;
        return encode_frame(P::ID, &body, dst);
    };

    // Stream ID + body through the compressor when the threshold is
    // met (see `PacketCompressionWriter`): no temp body buffer, and
    // `dst` stays untouched until encoding has fully succeeded.
    let level = compression_level.map_or_else(Compression::fast, |l| Compression::new(l.min(9)));
    let mut writer = PacketCompressionWriter::new(threshold, level);
    let id = VarInt(P::ID);
    let mut id_buf = [0u8; VarInt::MAX_BYTES];
    let mut id_slice = &mut id_buf[..];
    id.encode(&mut id_slice)?;
    writer.put_slice(&id_buf[..id.encoded_size()]);
    packet.encode_body(&mut writer)?;

    match writer.finish()? {
        PacketCompressionFinish::Compressed(compressed, uncompressed_len) => {
            let data_len_i32 =
                i32::try_from(uncompressed_len).map_err(|_| Error::InvalidPacketLength {
                    length: i32::MAX,
                    max: DEFAULT_MAX_PACKET_SIZE,
                })?;
            let data_len = VarInt(data_len_i32);
            let frame_len = data_len.encoded_size() + compressed.len();
            let frame_len_i32 =
                i32::try_from(frame_len).map_err(|_| Error::InvalidPacketLength {
                    length: i32::MAX,
                    max: DEFAULT_MAX_PACKET_SIZE,
                })?;
            dst.reserve(VarInt(frame_len_i32).encoded_size() + frame_len);
            VarInt(frame_len_i32).encode(dst)?;
            data_len.encode(dst)?;
            dst.put_slice(&compressed);
        }
        PacketCompressionFinish::Plain(buffered) => {
            // Below threshold: Data Length = 0 framing, body already
            // contains the ID VarInt.
            let frame_len = VarInt(0).encoded_size() + buffered.len();
            let frame_len_i32 =
                i32::try_from(frame_len).map_err(|_| Error::InvalidPacketLength {
                    length: i32::MAX,
                    max: DEFAULT_MAX_PACKET_SIZE,
                })?;
            dst.reserve(VarInt(frame_len_i32).encoded_size() + frame_len);
            VarInt(frame_len_i32).encode(dst)?;
            VarInt(0).encode(dst)?;
            dst.put_slice(&buffered);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use bytes::BytesMut;

    use super::*;
    use crate::packet::status::{PingRequest, StatusResponse};

    #[test]
    fn partial_frame_returns_none_without_consuming() {
        let mut buf = BytesMut::new();
        encode_packet(&PingRequest { timestamp: 42 }, &mut buf).unwrap();

        let mut partial = buf.split_to(buf.len() - 1);
        let original_len = partial.len();

        assert!(
            decode_frame(&mut partial, DEFAULT_MAX_PACKET_SIZE)
                .unwrap()
                .is_none()
        );
        assert_eq!(partial.len(), original_len);
    }

    #[test]
    fn frame_roundtrip() {
        let mut buf = BytesMut::new();
        let ping = PingRequest {
            timestamp: 123_456_789,
        };
        encode_packet(&ping, &mut buf).unwrap();

        let raw = decode_frame(&mut buf, DEFAULT_MAX_PACKET_SIZE)
            .unwrap()
            .expect("expected complete frame");
        assert_eq!(raw.id, PingRequest::ID);
        let decoded: PingRequest = raw.decode_as().unwrap();
        assert_eq!(decoded, ping);
        assert!(buf.is_empty());
    }

    #[test]
    fn compressed_below_and_above_threshold_roundtrip() {
        let comp = CompressionConfig::new(32);

        // 1. Below threshold (PingRequest is 9 bytes total < 32).
        let mut buf = BytesMut::new();
        let ping = PingRequest { timestamp: 999 };
        encode_packet_with_compression(&ping, &mut buf, Some(comp.threshold)).unwrap();
        let raw = decode_frame_with_compression(&mut buf, DEFAULT_MAX_PACKET_SIZE, Some(comp))
            .unwrap()
            .unwrap();
        assert_eq!(raw.decode_as::<PingRequest>().unwrap(), ping);

        // 2. Above threshold (large StatusResponse).
        let big = StatusResponse {
            json: "A".repeat(512),
        };
        encode_packet_with_compression(&big, &mut buf, Some(comp.threshold)).unwrap();
        let raw = decode_frame_with_compression(&mut buf, DEFAULT_MAX_PACKET_SIZE, Some(comp))
            .unwrap()
            .unwrap();
        assert_eq!(raw.decode_as::<StatusResponse>().unwrap(), big);
    }

    #[test]
    fn decode_as_rejects_id_mismatch_and_trailing_bytes() {
        let raw_wrong_id = RawPacket {
            id: PingRequest::ID + 1,
            payload: Bytes::copy_from_slice(&0i64.to_be_bytes()),
        };
        assert!(raw_wrong_id.decode_as::<PingRequest>().is_err());

        let raw_trailing = RawPacket {
            id: PingRequest::ID,
            payload: Bytes::from_static(&[0, 0, 0, 0, 0, 0, 0, 1, 0xFF]),
        };
        assert!(raw_trailing.decode_as::<PingRequest>().is_err());
    }

    #[test]
    fn peek_raw_frame_id_matches_decode() {
        // Uncompressed.
        let mut frame = BytesMut::new();
        encode_frame(0x2A, b"hello", &mut frame).unwrap();
        assert_eq!(peek_raw_frame_id(&frame, None), Some(0x2A));

        // Compressed above threshold (payload forces compression).
        let comp = CompressionConfig {
            threshold: 4,
            max_uncompressed_size: 1_048_576,
        };
        let payload = vec![7u8; 512];
        let mut cframe = BytesMut::new();
        encode_frame_with_compression_level(0x2B, &payload, &mut cframe, Some(4), None).unwrap();
        assert_eq!(peek_raw_frame_id(&cframe, Some(comp)), Some(0x2B));

        // Compressed below threshold (data_len == 0 path).
        let mut sframe = BytesMut::new();
        encode_frame_with_compression_level(0x2C, b"hi", &mut sframe, Some(256), None).unwrap();
        assert_eq!(peek_raw_frame_id(&sframe, Some(comp)), Some(0x2C));

        // Malformed inputs peek as None (caller falls back to decode).
        assert_eq!(peek_raw_frame_id(&[0x80], None), None);
        assert_eq!(peek_raw_frame_id(&[], None), None);
        assert_eq!(peek_raw_frame_id(&[0x7F, 0x01], None), None);

        // Prefix peek: payload prefix without full inflation, and
        // level-aware packet encoding round-trips through decode.
        let (id, prefix) = peek_raw_frame_prefix(&cframe, Some(comp), 16).unwrap();
        assert_eq!(id, 0x2B);
        assert_eq!(prefix, vec![7u8; 16]);
        let (id_u, prefix_u) = peek_raw_frame_prefix(&frame, None, 3).unwrap();
        assert_eq!(id_u, 0x2A);
        assert_eq!(prefix_u, b"hel".to_vec());

        let mut lvl = BytesMut::new();
        encode_frame_with_compression_level(0x2B, &payload, &mut lvl, Some(4), Some(9)).unwrap();
        let decoded = decode_raw_frame_slice(&lvl, 1 << 20, Some(comp)).unwrap();
        assert_eq!(decoded.id, 0x2B);
        assert_eq!(&decoded.payload[..], &payload[..]);
    }

    #[test]
    fn rejects_invalid_and_malformed_compressed_frames() {
        let comp = CompressionConfig {
            threshold: 16,
            max_uncompressed_size: 64,
        };

        // Zero and negative frame lengths must be rejected.
        let mut zero_len = BytesMut::new();
        VarInt(0).encode(&mut zero_len).unwrap();
        assert!(matches!(
            decode_frame(&mut zero_len, DEFAULT_MAX_PACKET_SIZE),
            Err(Error::InvalidPacketLength { length: 0, .. })
        ));

        let mut neg_len = BytesMut::new();
        VarInt(-1).encode(&mut neg_len).unwrap();
        assert!(matches!(
            decode_frame(&mut neg_len, DEFAULT_MAX_PACKET_SIZE),
            Err(Error::InvalidPacketLength { length: -1, .. })
        ));

        // Oversized frame length must be rejected.
        let mut oversized = BytesMut::new();
        VarInt(1024).encode(&mut oversized).unwrap();
        assert!(matches!(
            decode_frame(&mut oversized, 128),
            Err(Error::InvalidPacketLength {
                length: 1024,
                max: 128
            })
        ));

        // Negative uncompressed Data Length in compressed mode.
        let mut bad_body = BytesMut::new();
        VarInt(-5).encode(&mut bad_body).unwrap();
        let mut frame = BytesMut::new();
        VarInt(bad_body.len() as i32).encode(&mut frame).unwrap();
        frame.extend_from_slice(&bad_body);
        assert!(matches!(
            decode_frame_with_compression(&mut frame, DEFAULT_MAX_PACKET_SIZE, Some(comp)),
            Err(Error::Compression(_))
        ));

        // Declared Data Length below threshold (non-zero) must be rejected.
        bad_body.clear();
        VarInt(8).encode(&mut bad_body).unwrap();
        bad_body.extend_from_slice(&[0x78, 0x9c]);
        frame.clear();
        VarInt(bad_body.len() as i32).encode(&mut frame).unwrap();
        frame.extend_from_slice(&bad_body);
        assert!(matches!(
            decode_frame_with_compression(&mut frame, DEFAULT_MAX_PACKET_SIZE, Some(comp)),
            Err(Error::Compression(_))
        ));

        // Declared Data Length exceeding max_uncompressed_size must be rejected.
        bad_body.clear();
        VarInt(128).encode(&mut bad_body).unwrap();
        frame.clear();
        VarInt(bad_body.len() as i32).encode(&mut frame).unwrap();
        frame.extend_from_slice(&bad_body);
        assert!(matches!(
            decode_frame_with_compression(&mut frame, DEFAULT_MAX_PACKET_SIZE, Some(comp)),
            Err(Error::Compression(_))
        ));

        // Corrupt zlib stream with valid declared length must be rejected.
        bad_body.clear();
        VarInt(32).encode(&mut bad_body).unwrap();
        bad_body.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        frame.clear();
        VarInt(bad_body.len() as i32).encode(&mut frame).unwrap();
        frame.extend_from_slice(&bad_body);
        assert!(matches!(
            decode_frame_with_compression(&mut frame, DEFAULT_MAX_PACKET_SIZE, Some(comp)),
            Err(Error::Compression(_))
        ));
    }

    #[test]
    fn peek_into_matches_two_call_sequence() {
        let comp = CompressionConfig {
            threshold: 4,
            max_uncompressed_size: 1_048_576,
        };
        let payload = vec![7u8; 512];
        let mut cframe = BytesMut::new();
        encode_frame_with_compression_level(0x2B, &payload, &mut cframe, Some(4), None).unwrap();
        let mut uframe = BytesMut::new();
        encode_frame(0x2A, b"hello movement", &mut uframe).unwrap();
        let mut sframe = BytesMut::new();
        encode_frame_with_compression_level(0x2C, b"hi", &mut sframe, Some(256), None).unwrap();

        let mut scratch = Vec::new();
        for (frame, compression) in [
            (&cframe[..], Some(comp)),
            (&uframe[..], None),
            (&sframe[..], Some(comp)),
        ] {
            // Split across reads: an incomplete frame (as a partial
            // read would present) peeks as None, never a wrong ID.
            assert_eq!(
                peek_raw_frame_prefix_into(
                    &frame[..frame.len() - 1],
                    compression,
                    16,
                    &mut scratch
                ),
                None
            );
            for max_prefix in [0usize, 1, 16, 512, 1024] {
                let expected = peek_raw_frame_prefix(frame, compression, max_prefix);
                let got = peek_raw_frame_prefix_into(frame, compression, max_prefix, &mut scratch);
                assert_eq!(got, peek_raw_frame_id(frame, compression));
                assert_eq!(got, expected.as_ref().map(|(id, _)| *id));
                if let Some((_, prefix)) = &expected {
                    assert_eq!(&scratch[..], &prefix[..]);
                }
            }
        }

        // Scratch allocation is retained and reused across calls.
        assert!(scratch.capacity() >= 512);
        let cap = scratch.capacity();
        assert_eq!(
            peek_raw_frame_prefix_into(&uframe, None, 3, &mut scratch),
            Some(0x2A)
        );
        assert_eq!(scratch.capacity(), cap);
        assert_eq!(&scratch[..], b"hel");

        // Malformed inputs still peek as None with a scratch buffer.
        assert_eq!(
            peek_raw_frame_prefix_into(&[0x80], None, 16, &mut scratch),
            None
        );
        assert_eq!(
            peek_raw_frame_prefix_into(&[], Some(comp), 16, &mut scratch),
            None
        );
    }

    #[test]
    fn compressed_frame_with_huge_claimed_length_is_rejected_cleanly() {
        // A tiny valid zlib stream that decompresses to 5 bytes, framed
        // with a Data Length claiming ~8 MB (just below the 8 MiB max).
        // The decoder must not preallocate the claimed length; it hits EOF
        // and rejects the length mismatch.
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(b"hello").unwrap();
        let compressed = encoder.finish().unwrap();

        let mut body = BytesMut::new();
        VarInt(8_000_000).encode(&mut body).unwrap();
        body.extend_from_slice(&compressed);
        let mut frame = BytesMut::new();
        VarInt(i32::try_from(body.len()).unwrap())
            .encode(&mut frame)
            .unwrap();
        frame.extend_from_slice(&body);

        let comp = CompressionConfig {
            threshold: 4,
            max_uncompressed_size: 8 * 1024 * 1024,
        };
        assert!(matches!(
            decode_frame_with_compression(&mut frame, DEFAULT_MAX_PACKET_SIZE, Some(comp)),
            Err(Error::Compression(_))
        ));
    }

    #[test]
    fn frame_peeker_matches_free_peek_functions() {
        let comp = CompressionConfig {
            threshold: 4,
            max_uncompressed_size: 1_048_576,
        };
        let payload = vec![7u8; 512];
        let mut cframe = BytesMut::new();
        encode_frame_with_compression_level(0x2B, &payload, &mut cframe, Some(4), None).unwrap();
        let mut uframe = BytesMut::new();
        encode_frame(0x2A, b"hello movement", &mut uframe).unwrap();
        // data_len == 0 framing (below threshold).
        let mut sframe = BytesMut::new();
        encode_frame_with_compression_level(0x2C, b"hi", &mut sframe, Some(256), None).unwrap();

        let mut peeker = FramePeeker::new();
        let mut out = Vec::new();
        for (frame, compression) in [
            (&cframe[..], Some(comp)),
            (&uframe[..], None),
            (&sframe[..], Some(comp)),
        ] {
            for max_prefix in [0usize, 1, 16, 512, 1024] {
                let expected = peek_raw_frame_prefix(frame, compression, max_prefix);
                let id = peeker.peek_id_and_prefix(frame, compression, |_| max_prefix, &mut out);
                assert_eq!(id, peek_raw_frame_id(frame, compression));
                assert_eq!(id, expected.as_ref().map(|(id, _)| *id));
                if let Some((_, prefix)) = &expected {
                    assert_eq!(&out[..], &prefix[..], "max_prefix={max_prefix}");
                }
            }
        }

        // `need_prefix == 0` is consulted with the decoded ID and copies nothing.
        let mut seen = None;
        assert_eq!(
            peeker.peek_id_and_prefix(
                &cframe,
                Some(comp),
                |id| {
                    seen = Some(id);
                    0
                },
                &mut out
            ),
            Some(0x2B)
        );
        assert_eq!(seen, Some(0x2B));
        assert!(out.is_empty());
    }

    #[test]
    fn frame_peeker_rejects_corrupt_and_truncated_streams() {
        let comp = CompressionConfig {
            threshold: 4,
            max_uncompressed_size: 1_048_576,
        };
        let mut peeker = FramePeeker::new();
        let mut out = Vec::new();

        let frame_with = |data_len: i32, content: &[u8]| {
            let mut body = BytesMut::new();
            VarInt(data_len).encode(&mut body).unwrap();
            body.extend_from_slice(content);
            let mut frame = BytesMut::new();
            VarInt(i32::try_from(body.len()).unwrap())
                .encode(&mut frame)
                .unwrap();
            frame.extend_from_slice(&body);
            frame
        };

        // Corrupt zlib stream (invalid header) with a valid declared length.
        let corrupt = frame_with(32, &[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(
            peeker.peek_id_and_prefix(&corrupt, Some(comp), |_| 16, &mut out),
            None
        );

        // Truncated to the zlib header only: no packet ID can be read.
        let truncated = frame_with(64, &[0x78, 0x9C]);
        assert_eq!(
            peeker.peek_id_and_prefix(&truncated, Some(comp), |_| 16, &mut out),
            None
        );

        // data_len == 0 but no ID byte.
        let empty_plain = frame_with(0, &[]);
        assert_eq!(
            peeker.peek_id_and_prefix(&empty_plain, Some(comp), |_| 16, &mut out),
            None
        );

        // Claimed Data Length above max_uncompressed_size.
        let oversized = frame_with(1_048_577, &[0x78, 0x9C]);
        assert_eq!(
            peeker.peek_id_and_prefix(&oversized, Some(comp), |_| 16, &mut out),
            None
        );

        // Malformed frame length / empty input.
        assert_eq!(
            peeker.peek_id_and_prefix(&[0x80], None, |_| 16, &mut out),
            None
        );
        assert_eq!(peeker.peek_id_and_prefix(&[], None, |_| 16, &mut out), None);

        // Recovering after a failure: the peeker resets per frame.
        let mut frame = BytesMut::new();
        encode_frame_with_compression_level(0x2B, &[3u8; 64], &mut frame, Some(4), None).unwrap();
        assert_eq!(
            peeker.peek_id_and_prefix(&frame, Some(comp), |_| 8, &mut out),
            Some(0x2B)
        );
        assert_eq!(&out[..], &[3u8; 8]);
    }

    #[test]
    fn frame_peeker_stays_within_one_frame_of_a_back_to_back_buffer() {
        let comp = CompressionConfig {
            threshold: 4,
            max_uncompressed_size: 1_048_576,
        };
        let mut wire = BytesMut::new();
        encode_frame(0x10, b"abcd", &mut wire).unwrap();
        encode_frame_with_compression_level(0x11, &[9u8; 128], &mut wire, Some(4), None).unwrap();
        encode_frame(0x12, b"wxyz", &mut wire).unwrap();
        let wire = wire.freeze();

        // Recover each frame's span from its length prefix.
        let mut spans = Vec::new();
        let mut offset = 0usize;
        while offset < wire.len() {
            let mut peek = &wire[offset..];
            let frame_len = VarInt::decode(&mut peek).unwrap().0 as usize;
            let header_len = wire.len() - offset - peek.len();
            spans.push((offset, offset + header_len + frame_len));
            offset += header_len + frame_len;
        }
        assert_eq!(spans.len(), 3);

        let mut peeker = FramePeeker::new();
        let mut out = Vec::new();
        for (i, &(start, end)) in spans.iter().enumerate() {
            let compression = if i == 1 { Some(comp) } else { None };
            // Request more prefix than this frame holds: following frames
            // must never leak into the result.
            let id = peeker.peek_id_and_prefix(&wire[start..end], compression, |_| 4096, &mut out);
            assert_eq!(id, Some(0x10 + i as i32));
            let expected: Vec<u8> = match i {
                0 => b"abcd".to_vec(),
                1 => vec![9u8; 128],
                _ => b"wxyz".to_vec(),
            };
            assert_eq!(&out[..], &expected[..], "frame {i}");
        }

        // A slice spanning several frames still only peeks the first one.
        assert_eq!(
            peeker.peek_id_and_prefix(&wire, None, |_| 4096, &mut out),
            Some(0x10)
        );
        assert_eq!(&out[..], b"abcd");
    }

    /// Packet whose body encoding mixes `chunk_mut`/`advance_mut`,
    /// per-byte `put_u8`, and a bulk `put_slice`, to exercise every
    /// `BufMut` path of the streaming compression writer.
    struct ChunkyBodyPacket {
        data: Vec<u8>,
    }

    impl Packet for ChunkyBodyPacket {
        const ID: i32 = 0x7E;
        const STATE: crate::state::ConnectionState = crate::state::ConnectionState::Play;
        const DIRECTION: crate::packet::PacketDirection =
            crate::packet::PacketDirection::Clientbound;

        fn decode_body(buf: &mut impl bytes::Buf) -> Result<Self> {
            let mut marker = [0u8; 2];
            buf.copy_to_slice(&mut marker);
            assert_eq!(marker, [0xAB, 0xCD]);
            let len = VarInt::decode(buf)?.0 as usize;
            let mut data = vec![0u8; len];
            buf.copy_to_slice(&mut data);
            Ok(Self { data })
        }

        fn encode_body(&self, buf: &mut impl BufMut) -> Result<()> {
            {
                let chunk = buf.chunk_mut();
                chunk.write_byte(0, 0xAB);
                chunk.write_byte(1, 0xCD);
                // SAFETY: 2 initialized bytes were written above.
                unsafe { buf.advance_mut(2) };
            }
            VarInt(i32::try_from(self.data.len()).unwrap()).encode(buf)?;
            let (head, tail) = self.data.split_at(self.data.len() / 2);
            for &b in head {
                buf.put_u8(b);
            }
            buf.put_slice(tail);
            Ok(())
        }
    }

    #[test]
    fn encode_packet_streaming_matches_threshold_boundaries() {
        let comp = CompressionConfig::new(32);
        // (payload size, expect compressed?) — body is marker(2) +
        // VarInt(len) + data; with the 1-byte ID the uncompressed
        // length for data=27 is 1+2+1+27 = 31 (< 32, plain) and for
        // data=28 it is 32 (>= threshold, compressed).
        for (data_len, expect_compressed) in [(0usize, false), (27, false), (28, true), (512, true)]
        {
            for level in [None, Some(9)] {
                let pkt = ChunkyBodyPacket {
                    data: vec![0x5A; data_len],
                };
                let mut wire = BytesMut::new();
                encode_packet_with_compression_level(&pkt, &mut wire, Some(comp.threshold), level)
                    .unwrap();

                // Inspect Data Length directly: 0 means plain framing.
                let mut peek: &[u8] = &wire;
                let _frame_len = VarInt::decode(&mut peek).unwrap().0;
                let data_len_wire = VarInt::decode(&mut peek).unwrap().0;
                assert_eq!(
                    data_len_wire != 0,
                    expect_compressed,
                    "data_len={data_len} level={level:?}"
                );

                let raw = decode_raw_frame_slice(&wire, 1 << 20, Some(comp)).unwrap();
                assert_eq!(raw.id, ChunkyBodyPacket::ID);
                let decoded: ChunkyBodyPacket = raw.decode_as().unwrap();
                assert_eq!(decoded.data, pkt.data);
            }
        }

        // Uncompressed (no threshold) path still round-trips.
        let pkt = ChunkyBodyPacket {
            data: vec![1, 2, 3],
        };
        let mut wire = BytesMut::new();
        encode_packet_with_compression_level(&pkt, &mut wire, None, None).unwrap();
        let raw = decode_frame(&mut wire, DEFAULT_MAX_PACKET_SIZE)
            .unwrap()
            .unwrap();
        assert_eq!(raw.decode_as::<ChunkyBodyPacket>().unwrap().data, pkt.data);
    }

    /// Packet whose body first writes enough bytes to spill a
    /// small-threshold compression writer into its zlib encoder, then
    /// issues a bulk `put_bytes` (5000 bytes — far beyond one
    /// `chunk_mut`), then a varied tail checked byte-for-byte.
    struct PutBytesPacket {
        bulk_count: usize,
        tail: Vec<u8>,
    }

    impl Packet for PutBytesPacket {
        const ID: i32 = 0x7D;
        const STATE: crate::state::ConnectionState = crate::state::ConnectionState::Play;
        const DIRECTION: crate::packet::PacketDirection =
            crate::packet::PacketDirection::Clientbound;

        fn decode_body(buf: &mut impl bytes::Buf) -> Result<Self> {
            let mut prefix = [0u8; 64];
            buf.copy_to_slice(&mut prefix);
            assert_eq!(prefix, [0x11; 64]);
            let bulk_count = VarInt::decode(buf)?.0 as usize;
            let mut bulk = vec![0u8; bulk_count];
            buf.copy_to_slice(&mut bulk);
            assert!(bulk.iter().all(|&b| b == 0xAB), "bulk fill corrupted");
            let tail_len = VarInt::decode(buf)?.0 as usize;
            let mut tail = vec![0u8; tail_len];
            buf.copy_to_slice(&mut tail);
            Ok(Self { bulk_count, tail })
        }

        fn encode_body(&self, buf: &mut impl BufMut) -> Result<()> {
            // 64 bytes: with a small threshold this alone spills the
            // streaming writer into its encoder state.
            buf.put_slice(&[0x11; 64]);
            VarInt(i32::try_from(self.bulk_count).unwrap()).encode(buf)?;
            buf.put_bytes(0xAB, self.bulk_count);
            VarInt(i32::try_from(self.tail.len()).unwrap()).encode(buf)?;
            buf.put_slice(&self.tail);
            Ok(())
        }
    }

    #[test]
    fn put_bytes_after_spill_roundtrips() {
        // Threshold 32 << 64+ bytes already written, so the writer is
        // in the spilled (encoder) state when `put_bytes(0xAB, 5000)`
        // runs. The trait-default `put_bytes` used to panic there
        // because spilled `remaining_mut` reported only the small
        // scratch spare capacity.
        let comp = CompressionConfig::new(32);
        let pkt = PutBytesPacket {
            bulk_count: 5000,
            tail: (0..37u8).collect(),
        };
        let mut wire = BytesMut::new();
        encode_packet_with_compression(&pkt, &mut wire, Some(comp.threshold)).unwrap();

        // Compressed framing must have been used (Data Length != 0).
        let mut peek: &[u8] = &wire;
        let _frame_len = VarInt::decode(&mut peek).unwrap().0;
        assert_ne!(VarInt::decode(&mut peek).unwrap().0, 0);

        let raw = decode_raw_frame_slice(&wire, 1 << 20, Some(comp)).unwrap();
        assert_eq!(raw.id, PutBytesPacket::ID);
        let decoded: PutBytesPacket = raw.decode_as().unwrap();
        assert_eq!(decoded.bulk_count, pkt.bulk_count);
        assert_eq!(decoded.tail, pkt.tail);
    }

    #[test]
    fn put_bytes_below_threshold_roundtrips() {
        // Same bulk write, but a threshold above the total size keeps
        // the writer in its pre-spill (plain) state; the frame must
        // use Data Length == 0 framing and still round-trip.
        let comp = CompressionConfig::new(8192);
        let pkt = PutBytesPacket {
            bulk_count: 5000,
            tail: (0..37u8).collect(),
        };
        let mut wire = BytesMut::new();
        encode_packet_with_compression(&pkt, &mut wire, Some(comp.threshold)).unwrap();

        let mut peek: &[u8] = &wire;
        let _frame_len = VarInt::decode(&mut peek).unwrap().0;
        assert_eq!(VarInt::decode(&mut peek).unwrap().0, 0);

        let raw = decode_raw_frame_slice(&wire, 1 << 20, Some(comp)).unwrap();
        assert_eq!(raw.id, PutBytesPacket::ID);
        let decoded: PutBytesPacket = raw.decode_as().unwrap();
        assert_eq!(decoded.bulk_count, pkt.bulk_count);
        assert_eq!(decoded.tail, pkt.tail);
    }

    #[test]
    fn peek_claimed_lengths_beyond_supplied_bytes_do_not_panic() {
        // Compression on, with a claimed uncompressed Data Length far
        // larger than the bytes actually supplied, and a claimed
        // frame length larger than the whole buffer: peek must return
        // `None` (caller falls back to full decode) instead of
        // panicking by slicing the decoder input at the claimed
        // length or reading past the frame.
        let comp = CompressionConfig {
            threshold: 4,
            max_uncompressed_size: 1 << 20,
        };
        let mut scratch = Vec::new();

        // Claimed Data Length (100_000) >> actual compressed bytes.
        let mut body = BytesMut::new();
        VarInt(100_000).encode(&mut body).unwrap();
        body.extend_from_slice(&[0x78, 0x9C, 0x63, 0x60, 0x00]);
        let mut frame = BytesMut::new();
        VarInt(i32::try_from(body.len()).unwrap())
            .encode(&mut frame)
            .unwrap();
        frame.extend_from_slice(&body);
        assert_eq!(peek_raw_frame_id(&frame, Some(comp)), None);
        assert_eq!(
            peek_raw_frame_prefix_into(&frame, Some(comp), 16, &mut scratch),
            None
        );

        // Claimed frame length (500) >> actual supplied bytes.
        let mut truncated = BytesMut::new();
        VarInt(500).encode(&mut truncated).unwrap();
        VarInt(400).encode(&mut truncated).unwrap();
        truncated.extend_from_slice(&[0x78, 0x9C, 0x63]);
        assert_eq!(peek_raw_frame_id(&truncated, Some(comp)), None);
        assert_eq!(
            peek_raw_frame_prefix_into(&truncated, Some(comp), 16, &mut scratch),
            None
        );

        // A valid compressed frame with trailing bytes after it still
        // peeks its ID/prefix from its own frame bytes only.
        let payload = vec![7u8; 512];
        let mut cframe = BytesMut::new();
        encode_frame_with_compression_level(0x2B, &payload, &mut cframe, Some(4), None).unwrap();
        let mut with_trailing = cframe.to_vec();
        with_trailing.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(peek_raw_frame_id(&with_trailing, Some(comp)), Some(0x2B));
        let (id, prefix) = peek_raw_frame_prefix(&with_trailing, Some(comp), 16).unwrap();
        assert_eq!(id, 0x2B);
        assert_eq!(prefix, vec![7u8; 16]);
    }

    // --- Plan 11.1 deterministic fuzz regression (hand-rolled, no deps) ---
    struct FuzzRng(u64);
    impl FuzzRng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            if n == 0 {
                0
            } else {
                (self.next_u64() % n as u64) as usize
            }
        }
        fn byte(&mut self) -> u8 {
            (self.next_u64() >> 56) as u8
        }
    }

    fn fuzz_bytes(rng: &mut FuzzRng, len: usize) -> Vec<u8> {
        (0..len).map(|_| rng.byte()).collect()
    }

    fn fuzz_mutate(rng: &mut FuzzRng, base: &[u8]) -> Vec<u8> {
        let mut data = base.to_vec();
        if data.is_empty() {
            let len = rng.below(8);
            return fuzz_bytes(rng, len);
        }
        for _ in 0..1 + rng.below(4) {
            let pos = rng.below(data.len());
            data[pos] ^= rng.byte() | 1;
        }
        if rng.below(4) == 0 {
            data.truncate(rng.below(data.len() + 1));
        }
        data
    }

    #[test]
    fn fuzz_regression_frame_decoders_random_bytes_no_panic() {
        let comp = CompressionConfig {
            threshold: 16,
            max_uncompressed_size: 1024,
        };
        let variants = [None, Some(comp), Some(CompressionConfig::new(256))];
        let mut rng = FuzzRng(0xC0DE_C001);
        let mut scratch = Vec::new();
        for i in 0..2000 {
            let len = rng.below(65);
            let data = fuzz_bytes(&mut rng, len);
            let compression = variants[i % variants.len()];
            let mut buf = BytesMut::from(&data[..]);
            let _ = decode_frame(&mut buf, 4096);
            let mut buf = BytesMut::from(&data[..]);
            let _ = decode_frame_with_compression(&mut buf, 4096, compression);
            let _ = decode_raw_frame_slice(&data, 4096, compression);
            let _ = peek_raw_frame_prefix_into(&data, compression, 16, &mut scratch);
        }
    }

    #[test]
    fn fuzz_regression_frame_decoders_mutated_valid_frames_no_panic() {
        let comp = CompressionConfig {
            threshold: 4,
            max_uncompressed_size: 8192,
        };
        let mut plain = BytesMut::new();
        encode_frame(0x2A, b"hello movement payload", &mut plain).unwrap();
        let mut compressed_frame = BytesMut::new();
        encode_frame_with_compression_level(
            0x2B,
            &vec![7u8; 512],
            &mut compressed_frame,
            Some(4),
            None,
        )
        .unwrap();
        let mut rng = FuzzRng(0xC0DE_C002);
        let mut scratch = Vec::new();
        for i in 0..2000 {
            let (base, compression) = if i % 2 == 0 {
                (&plain[..], None)
            } else {
                (&compressed_frame[..], Some(comp))
            };
            let data = fuzz_mutate(&mut rng, base);
            let mut buf = BytesMut::from(&data[..]);
            let _ = decode_frame_with_compression(&mut buf, 8192, compression);
            let _ = decode_raw_frame_slice(&data, 8192, compression);
            let _ = peek_raw_frame_prefix_into(&data, compression, 16, &mut scratch);
        }
    }

    #[test]
    fn compressed_frame_decompressing_past_declared_len_is_rejected() {
        use std::io::Write as _;
        // Zip-bomb guard: valid zlib stream inflating past declared Data Length.
        let comp = CompressionConfig {
            threshold: 16,
            max_uncompressed_size: 1024,
        };
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&[9u8; 100]).unwrap();
        let compressed = enc.finish().unwrap();
        let mut body = BytesMut::new();
        VarInt(32).encode(&mut body).unwrap();
        body.extend_from_slice(&compressed);
        let mut frame = BytesMut::new();
        VarInt(i32::try_from(body.len()).unwrap())
            .encode(&mut frame)
            .unwrap();
        frame.extend_from_slice(&body);
        assert!(matches!(
            decode_raw_frame_slice(&frame, 8192, Some(comp)),
            Err(Error::Compression(_))
        ));
        let mut buf = frame.clone();
        assert!(matches!(
            decode_frame_with_compression(&mut buf, 8192, Some(comp)),
            Err(Error::Compression(_))
        ));
        // Truncated raw slice surfaces UnexpectedEof, never a panic/short read.
        assert!(matches!(
            decode_raw_frame_slice(&[5, 1, 2], 4096, None),
            Err(Error::UnexpectedEof { needed: 3 })
        ));
    }
}
