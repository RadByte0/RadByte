//! Depth-limited Network NBT encoder and decoder.
//!
//! Modern Minecraft versions (1.20.2+) use **Network NBT** (root tag without a root name)
//! for registry data, dimension types, and chat components. Enforces [`MAX_NBT_DEPTH`]
//! to prevent stack-overflow attacks from maliciously nested payloads.

use std::collections::BTreeMap;

use bytes::{Buf, BufMut};

use crate::error::{Error, Result};

/// Maximum allowed nesting depth for NBT compounds and lists.
pub const MAX_NBT_DEPTH: usize = 512;

/// A Named Binary Tag (NBT) value.
#[derive(Debug, Clone, PartialEq)]
pub enum NbtTag {
    /// `TAG_Byte` (1).
    Byte(i8),
    /// `TAG_Short` (2).
    Short(i16),
    /// `TAG_Int` (3).
    Int(i32),
    /// `TAG_Long` (4).
    Long(i64),
    /// `TAG_Float` (5).
    Float(f32),
    /// `TAG_Double` (6).
    Double(f64),
    /// `TAG_Byte_Array` (7).
    ByteArray(Vec<i8>),
    /// `TAG_String` (8).
    String(String),
    /// `TAG_List` (9).
    List(Vec<NbtTag>),
    /// `TAG_Compound` (10).
    Compound(BTreeMap<String, NbtTag>),
    /// `TAG_Int_Array` (11).
    IntArray(Vec<i32>),
    /// `TAG_Long_Array` (12).
    LongArray(Vec<i64>),
}

impl NbtTag {
    /// Returns the numeric NBT tag type ID.
    #[must_use]
    pub const fn tag_id(&self) -> u8 {
        match self {
            Self::Byte(_) => 1,
            Self::Short(_) => 2,
            Self::Int(_) => 3,
            Self::Long(_) => 4,
            Self::Float(_) => 5,
            Self::Double(_) => 6,
            Self::ByteArray(_) => 7,
            Self::String(_) => 8,
            Self::List(_) => 9,
            Self::Compound(_) => 10,
            Self::IntArray(_) => 11,
            Self::LongArray(_) => 12,
        }
    }
}

/// Maximum cumulative allocation a single NBT document may cause while
/// decoding (`16 MiB`). A tiny input can otherwise expand into a far larger
/// in-memory tree (long lists of compound tags, arrays), so every allocation
/// branch charges this budget before allocating.
pub const MAX_NBT_ALLOC_BYTES: usize = 16 * 1024 * 1024;

/// Charges `bytes` against the remaining NBT allocation `budget`.
fn charge_budget(budget: &mut usize, bytes: usize) -> Result<()> {
    *budget = budget.checked_sub(bytes).ok_or_else(|| {
        Error::Nbt(format!(
            "NBT document exceeds the {MAX_NBT_ALLOC_BYTES} byte allocation budget"
        ))
    })?;
    Ok(())
}

/// Decodes a Network NBT root tag (type ID followed directly by payload, no root name).
pub fn decode_network_nbt(buf: &mut impl Buf) -> Result<NbtTag> {
    if !buf.has_remaining() {
        return Err(Error::UnexpectedEof { needed: 1 });
    }
    let tag_id = buf.get_u8();
    if tag_id == 0 {
        return Err(Error::Nbt("unexpected TAG_End at root".into()));
    }
    let mut budget = MAX_NBT_ALLOC_BYTES;
    decode_payload(buf, tag_id, 0, &mut budget)
}

/// Encodes a Network NBT root tag (type ID followed directly by payload, no root name).
pub fn encode_network_nbt(tag: &NbtTag, buf: &mut impl BufMut) -> Result<()> {
    buf.put_u8(tag.tag_id());
    encode_payload(tag, buf, 0)
}

/// Decodes a standard named NBT root tag (type ID + 2-byte root name + payload), as used in `.mca` and `level.dat`.
pub fn decode_named_nbt(buf: &mut impl Buf) -> Result<(String, NbtTag)> {
    if !buf.has_remaining() {
        return Err(Error::UnexpectedEof { needed: 1 });
    }
    let tag_id = buf.get_u8();
    if tag_id == 0 {
        return Err(Error::Nbt("unexpected TAG_End at root".into()));
    }
    let name = read_nbt_string(buf)?;
    let mut budget = MAX_NBT_ALLOC_BYTES;
    let tag = decode_payload(buf, tag_id, 0, &mut budget)?;
    Ok((name, tag))
}

/// Encodes a standard named NBT root tag (type ID + 2-byte root name + payload).
pub fn encode_named_nbt(name: &str, tag: &NbtTag, buf: &mut impl BufMut) -> Result<()> {
    buf.put_u8(tag.tag_id());
    write_nbt_string(name, buf)?;
    encode_payload(tag, buf, 0)
}

fn read_nbt_string(buf: &mut impl Buf) -> Result<String> {
    if buf.remaining() < 2 {
        return Err(Error::UnexpectedEof {
            needed: 2 - buf.remaining(),
        });
    }
    let len = usize::from(buf.get_u16());
    if buf.remaining() < len {
        return Err(Error::UnexpectedEof {
            needed: len - buf.remaining(),
        });
    }
    let mut raw = vec![0u8; len];
    buf.copy_to_slice(&mut raw);
    String::from_utf8(raw).map_err(|e| Error::Nbt(format!("invalid utf8 string: {e}")))
}

fn write_nbt_string(s: &str, buf: &mut impl BufMut) -> Result<()> {
    let len =
        u16::try_from(s.len()).map_err(|_| Error::Nbt("NBT string exceeds 65535 bytes".into()))?;
    buf.put_u16(len);
    buf.put_slice(s.as_bytes());
    Ok(())
}

fn ensure_remaining(buf: &impl Buf, needed: usize) -> Result<()> {
    if buf.remaining() < needed {
        Err(Error::UnexpectedEof {
            needed: needed - buf.remaining(),
        })
    } else {
        Ok(())
    }
}

fn decode_payload(
    buf: &mut impl Buf,
    root_tag_id: u8,
    initial_depth: usize,
    budget: &mut usize,
) -> Result<NbtTag> {
    enum Frame {
        List {
            elem_id: u8,
            remaining: usize,
            list: Vec<NbtTag>,
        },
        Compound {
            map: BTreeMap<String, NbtTag>,
            pending_key: String,
        },
    }

    let mut stack: Vec<Frame> = Vec::new();
    let mut current_tag_id = root_tag_id;

    loop {
        let depth = initial_depth + stack.len();
        if depth > MAX_NBT_DEPTH {
            return Err(Error::Nbt(format!(
                "exceeded max NBT depth {MAX_NBT_DEPTH}"
            )));
        }

        let completed_tag: NbtTag = match current_tag_id {
            1 => {
                ensure_remaining(buf, 1)?;
                NbtTag::Byte(buf.get_i8())
            }
            2 => {
                ensure_remaining(buf, 2)?;
                NbtTag::Short(buf.get_i16())
            }
            3 => {
                ensure_remaining(buf, 4)?;
                NbtTag::Int(buf.get_i32())
            }
            4 => {
                ensure_remaining(buf, 8)?;
                NbtTag::Long(buf.get_i64())
            }
            5 => {
                ensure_remaining(buf, 4)?;
                NbtTag::Float(buf.get_f32())
            }
            6 => {
                ensure_remaining(buf, 8)?;
                NbtTag::Double(buf.get_f64())
            }
            7 => {
                ensure_remaining(buf, 4)?;
                let len = buf.get_i32();
                if len < 0 {
                    return Err(Error::Nbt(format!("negative byte array len: {len}")));
                }
                let len = len as usize;
                ensure_remaining(buf, len)?;
                charge_budget(budget, len)?;
                let mut out = Vec::with_capacity(len);
                for _ in 0..len {
                    out.push(buf.get_i8());
                }
                NbtTag::ByteArray(out)
            }
            8 => {
                let s = read_nbt_string(buf)?;
                charge_budget(budget, s.len())?;
                NbtTag::String(s)
            }
            9 => {
                ensure_remaining(buf, 5)?;
                let elem_id = buf.get_u8();
                let len = buf.get_i32();
                if len < 0 {
                    return Err(Error::Nbt(format!("negative list len: {len}")));
                }
                let len = len as usize;
                if elem_id == 0 && len > 0 {
                    return Err(Error::Nbt(
                        "non-empty TAG_List with TAG_End elements".into(),
                    ));
                }
                if len == 0 {
                    NbtTag::List(Vec::new())
                } else {
                    // Estimate the final element vector, not the initial
                    // min(1024) capacity: the vector grows to `len` NbtTags.
                    charge_budget(budget, len.saturating_mul(std::mem::size_of::<NbtTag>()))?;
                    stack.push(Frame::List {
                        elem_id,
                        remaining: len,
                        list: Vec::with_capacity(len.min(1024)),
                    });
                    current_tag_id = elem_id;
                    continue;
                }
            }
            10 => {
                ensure_remaining(buf, 1)?;
                let child_id = buf.get_u8();
                if child_id == 0 {
                    NbtTag::Compound(BTreeMap::new())
                } else {
                    let pending_key = read_nbt_string(buf)?;
                    charge_budget(budget, pending_key.len())?;
                    stack.push(Frame::Compound {
                        map: BTreeMap::new(),
                        pending_key,
                    });
                    current_tag_id = child_id;
                    continue;
                }
            }
            11 => {
                ensure_remaining(buf, 4)?;
                let len = buf.get_i32();
                if len < 0 {
                    return Err(Error::Nbt(format!("negative int array len: {len}")));
                }
                let len = len as usize;
                ensure_remaining(buf, len.saturating_mul(4))?;
                charge_budget(budget, len.saturating_mul(4))?;
                let mut out = Vec::with_capacity(len);
                for _ in 0..len {
                    out.push(buf.get_i32());
                }
                NbtTag::IntArray(out)
            }
            12 => {
                ensure_remaining(buf, 4)?;
                let len = buf.get_i32();
                if len < 0 {
                    return Err(Error::Nbt(format!("negative long array len: {len}")));
                }
                let len = len as usize;
                ensure_remaining(buf, len.saturating_mul(8))?;
                charge_budget(budget, len.saturating_mul(8))?;
                let mut out = Vec::with_capacity(len);
                for _ in 0..len {
                    out.push(buf.get_i64());
                }
                NbtTag::LongArray(out)
            }
            other => return Err(Error::Nbt(format!("unknown NBT tag id: {other}"))),
        };

        let mut value = completed_tag;
        loop {
            match stack.pop() {
                None => return Ok(value),
                Some(Frame::List {
                    elem_id,
                    mut remaining,
                    mut list,
                }) => {
                    list.push(value);
                    remaining -= 1;
                    if remaining == 0 {
                        value = NbtTag::List(list);
                    } else {
                        stack.push(Frame::List {
                            elem_id,
                            remaining,
                            list,
                        });
                        current_tag_id = elem_id;
                        break;
                    }
                }
                Some(Frame::Compound {
                    mut map,
                    pending_key,
                }) => {
                    map.insert(pending_key, value);
                    ensure_remaining(buf, 1)?;
                    let child_id = buf.get_u8();
                    if child_id == 0 {
                        value = NbtTag::Compound(map);
                    } else {
                        let next_key = read_nbt_string(buf)?;
                        charge_budget(budget, next_key.len())?;
                        stack.push(Frame::Compound {
                            map,
                            pending_key: next_key,
                        });
                        current_tag_id = child_id;
                        break;
                    }
                }
            }
        }
    }
}

fn encode_payload(tag: &NbtTag, buf: &mut impl BufMut, depth: usize) -> Result<()> {
    if depth > MAX_NBT_DEPTH {
        return Err(Error::Nbt(format!(
            "exceeded max NBT depth {MAX_NBT_DEPTH}"
        )));
    }

    match tag {
        NbtTag::Byte(v) => buf.put_i8(*v),
        NbtTag::Short(v) => buf.put_i16(*v),
        NbtTag::Int(v) => buf.put_i32(*v),
        NbtTag::Long(v) => buf.put_i64(*v),
        NbtTag::Float(v) => buf.put_f32(*v),
        NbtTag::Double(v) => buf.put_f64(*v),
        NbtTag::ByteArray(arr) => {
            buf.put_i32(i32::try_from(arr.len()).map_err(|_| Error::Nbt("array too big".into()))?);
            for &v in arr {
                buf.put_i8(v);
            }
        }
        NbtTag::String(s) => write_nbt_string(s, buf)?,
        NbtTag::List(items) => {
            let elem_id = items.first().map_or(0, NbtTag::tag_id);
            buf.put_u8(elem_id);
            buf.put_i32(i32::try_from(items.len()).map_err(|_| Error::Nbt("list too big".into()))?);
            for item in items {
                if item.tag_id() != elem_id {
                    return Err(Error::Nbt("heterogeneous TAG_List is not allowed".into()));
                }
                encode_payload(item, buf, depth + 1)?;
            }
        }
        NbtTag::Compound(map) => {
            for (k, v) in map {
                buf.put_u8(v.tag_id());
                write_nbt_string(k, buf)?;
                encode_payload(v, buf, depth + 1)?;
            }
            buf.put_u8(0); // TAG_End
        }
        NbtTag::IntArray(arr) => {
            buf.put_i32(i32::try_from(arr.len()).map_err(|_| Error::Nbt("array too big".into()))?);
            for &v in arr {
                buf.put_i32(v);
            }
        }
        NbtTag::LongArray(arr) => {
            buf.put_i32(i32::try_from(arr.len()).map_err(|_| Error::Nbt("array too big".into()))?);
            for &v in arr {
                buf.put_i64(v);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use bytes::BytesMut;
    use fastnbt::{ByteArray, DeOpts, IntArray, LongArray, SerOpts, Value as FastNbtValue};

    use super::*;

    #[test]
    fn allocation_budget_rejects_nested_list_bomb_before_allocating() {
        // TAG_List of TAG_Byte claiming 1,048,576 elements: the estimated
        // element vector (len * size_of::<NbtTag>()) exceeds the 16 MiB
        // budget, so decoding is rejected up front even though the input
        // is tiny.
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[9, 1]);
        buf.extend_from_slice(&1_048_576i32.to_be_bytes());
        let err = decode_network_nbt(&mut buf).unwrap_err();
        assert!(matches!(err, Error::Nbt(_)), "{err:?}");

        // A small legitimate document still decodes.
        let mut ok = BytesMut::new();
        ok.extend_from_slice(&[7]); // TAG_Byte_Array
        ok.extend_from_slice(&16i32.to_be_bytes());
        ok.extend_from_slice(&[0u8; 16]);
        assert!(decode_network_nbt(&mut ok).is_ok());
    }

    #[test]
    fn network_nbt_roundtrip() {
        let mut root = BTreeMap::new();
        root.insert("name".into(), NbtTag::String("RadByte".into()));
        root.insert("protocol".into(), NbtTag::Int(777));
        root.insert(
            "tags".into(),
            NbtTag::List(vec![
                NbtTag::String("fast".into()),
                NbtTag::String("safe".into()),
            ]),
        );

        let tag = NbtTag::Compound(root);
        let mut buf = BytesMut::new();
        encode_network_nbt(&tag, &mut buf).unwrap();
        let decoded = decode_network_nbt(&mut buf).unwrap();
        assert_eq!(decoded, tag);
    }

    #[test]
    fn network_nbt_is_compatible_with_fastnbt() {
        let mut external_compound = HashMap::new();
        external_compound.insert("byte".into(), FastNbtValue::Byte(-7));
        external_compound.insert("short".into(), FastNbtValue::Short(32000));
        external_compound.insert("int".into(), FastNbtValue::Int(777));
        external_compound.insert("long".into(), FastNbtValue::Long(1_i64 << 40));
        external_compound.insert("float".into(), FastNbtValue::Float(1.25));
        external_compound.insert("double".into(), FastNbtValue::Double(-2.5));
        external_compound.insert(
            "byte_array".into(),
            FastNbtValue::ByteArray(ByteArray::new(vec![-1, 0, 1])),
        );
        external_compound.insert("string".into(), FastNbtValue::String("RadByte".into()));
        external_compound.insert(
            "list".into(),
            FastNbtValue::List(vec![FastNbtValue::Int(1), FastNbtValue::Int(2)]),
        );
        external_compound.insert(
            "int_array".into(),
            FastNbtValue::IntArray(IntArray::new(vec![-1, 0, 1])),
        );
        external_compound.insert(
            "long_array".into(),
            FastNbtValue::LongArray(LongArray::new(vec![-1, 0, 1])),
        );
        let external = FastNbtValue::Compound(external_compound);

        let fastnbt_wire = fastnbt::to_bytes_with_opts(&external, SerOpts::network_nbt()).unwrap();
        let mut fastnbt_input = BytesMut::from(fastnbt_wire.as_slice());
        let decoded_by_radbyte = decode_network_nbt(&mut fastnbt_input).unwrap();
        assert!(fastnbt_input.is_empty());
        assert_eq!(decoded_by_radbyte, to_radbyte_value(external.clone()));

        let mut radbyte_wire = BytesMut::new();
        encode_network_nbt(&decoded_by_radbyte, &mut radbyte_wire).unwrap();
        let decoded_by_fastnbt: FastNbtValue =
            fastnbt::from_bytes_with_opts(&radbyte_wire, DeOpts::network_nbt().max_seq_len(1024))
                .unwrap();
        assert_eq!(decoded_by_fastnbt, external);
    }

    fn to_radbyte_value(value: FastNbtValue) -> NbtTag {
        match value {
            FastNbtValue::Byte(value) => NbtTag::Byte(value),
            FastNbtValue::Short(value) => NbtTag::Short(value),
            FastNbtValue::Int(value) => NbtTag::Int(value),
            FastNbtValue::Long(value) => NbtTag::Long(value),
            FastNbtValue::Float(value) => NbtTag::Float(value),
            FastNbtValue::Double(value) => NbtTag::Double(value),
            FastNbtValue::String(value) => NbtTag::String(value),
            FastNbtValue::ByteArray(value) => NbtTag::ByteArray(value.into_inner()),
            FastNbtValue::IntArray(value) => NbtTag::IntArray(value.into_inner()),
            FastNbtValue::LongArray(value) => NbtTag::LongArray(value.into_inner()),
            FastNbtValue::List(values) => {
                NbtTag::List(values.into_iter().map(to_radbyte_value).collect())
            }
            FastNbtValue::Compound(values) => NbtTag::Compound(
                values
                    .into_iter()
                    .map(|(name, value)| (name, to_radbyte_value(value)))
                    .collect(),
            ),
        }
    }

    #[test]
    fn rejects_malformed_and_overly_deep_nbt() {
        let mut end_root = BytesMut::from(&[0u8][..]);
        assert!(matches!(
            decode_network_nbt(&mut end_root),
            Err(Error::Nbt(_))
        ));

        let mut unknown_tag = BytesMut::from(&[99u8][..]);
        assert!(matches!(
            decode_network_nbt(&mut unknown_tag),
            Err(Error::Nbt(_))
        ));

        let mut empty = BytesMut::new();
        assert!(matches!(
            decode_network_nbt(&mut empty),
            Err(Error::UnexpectedEof { needed: 1 })
        ));

        // Build nesting deeper than MAX_NBT_DEPTH (512).
        let mut deep = BytesMut::new();
        deep.put_u8(10); // Root TAG_Compound (no name in Network NBT)
        for _ in 0..=MAX_NBT_DEPTH + 1 {
            deep.put_u8(10); // child TAG_Compound
            deep.put_u16(1);
            deep.put_slice(b"a");
        }
        assert!(matches!(decode_network_nbt(&mut deep), Err(Error::Nbt(_))));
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

    #[test]
    fn fuzz_regression_decode_network_nbt_random_bytes_no_panic() {
        let mut rng = FuzzRng(0x4E42_7101);
        for _ in 0..2000 {
            let len = rng.below(81);
            let data: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
            let mut cursor = &data[..];
            let _ = decode_network_nbt(&mut cursor);
            let mut cursor = &data[..];
            let _ = decode_named_nbt(&mut cursor);
        }
    }

    #[test]
    fn fuzz_regression_decode_network_nbt_mutated_valid_no_panic() {
        let mut root = BTreeMap::new();
        root.insert("name".into(), NbtTag::String("RadByte".into()));
        root.insert("protocol".into(), NbtTag::Int(777));
        root.insert(
            "arrays".into(),
            NbtTag::Compound(BTreeMap::from([
                ("bytes".into(), NbtTag::ByteArray(vec![1, -2, 3])),
                ("ints".into(), NbtTag::IntArray(vec![-1, 0, 1])),
                ("longs".into(), NbtTag::LongArray(vec![1 << 40])),
                (
                    "list".into(),
                    NbtTag::List(vec![NbtTag::String("fast".into())]),
                ),
            ])),
        );
        let mut valid = BytesMut::new();
        encode_network_nbt(&NbtTag::Compound(root), &mut valid).unwrap();
        let mut rng = FuzzRng(0x4E42_7102);
        for _ in 0..2000 {
            let mut data = valid.to_vec();
            for _ in 0..1 + rng.below(4) {
                let pos = rng.below(data.len());
                data[pos] ^= rng.byte() | 1;
            }
            if rng.below(4) == 0 {
                data.truncate(rng.below(data.len() + 1));
            }
            let mut cursor = &data[..];
            let _ = decode_network_nbt(&mut cursor);
            let mut cursor = &data[..];
            let _ = decode_named_nbt(&mut cursor);
        }
    }

    #[test]
    fn rejects_negative_array_lengths_and_oversized_strings() {
        // Plan 11.2 security sweep: declared lengths must be rejected
        // before any allocation/read sized by them.
        let cases: Vec<Vec<u8>> = vec![
            vec![7, 0xFF, 0xFF, 0xFF, 0xFF],    // TAG_Byte_Array len -1
            vec![9, 1, 0xFF, 0xFF, 0xFF, 0xFF], // TAG_List len -1
            vec![11, 0xFF, 0xFF, 0xFF, 0xFF],   // TAG_Int_Array len -1
            vec![12, 0xFF, 0xFF, 0xFF, 0xFF],   // TAG_Long_Array len -1
            vec![9, 0, 0, 0, 0, 3],             // TAG_List elem TAG_End, len 3
            vec![8, 0, 100, b'a', b'b'],        // TAG_String claims 100, has 2
            vec![7, 0x7F, 0xFF, 0xFF, 0xFF],    // TAG_Byte_Array len i32::MAX
            vec![11, 0x7F, 0xFF, 0xFF, 0xFF],   // TAG_Int_Array len i32::MAX
        ];
        for data in cases {
            let mut cursor = &data[..];
            assert!(
                decode_network_nbt(&mut cursor).is_err(),
                "must reject: {data:02x?}"
            );
        }
    }
}
