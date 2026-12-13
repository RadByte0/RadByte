//! Criterion benches for the pure, network-free hot-path components that
//! `RadProxy`'s play forwarding calls on every frame:
//! `peek_raw_frame_id` / `peek_raw_frame_prefix` from `rad-core`
//! (`RadCore/src/protocol/codec.rs`), used in `RadProxy/src/proxy/play.rs`
//! with prefix sizes 40 / 512 / 16 (client -> backend) and 256 / 16
//! (backend -> client) to decide whether a frame needs inspection
//! (chat / plugin-message / keepalive handling) before paying full decode.
//!
//! `rad-proxy` is a binary crate (`src/main.rs` declares the modules
//! privately), so a bench target cannot import the proxy itself. These
//! benches therefore measure the `rad-core` functions the proxy hot path is
//! built from — no sockets, no tokio runtime. A true end-to-end proxy play
//! bench (move/chat/plugin forwarding over loopback TCP) needs a lib
//! target extracted from the binary crate; that is tracked as a Phase 8
//! follow-up in `docs/plans/SECURITY_AND_PERFORMANCE_PLAN.md` (item 0.2).
//! The canonical copies of the peek_id benches also live in
//! `RadCore/benches/protocol_bench.rs` (`peek_raw_frame` group).

use std::hint::black_box;

use bytes::BytesMut;
use criterion::{Criterion, criterion_group, criterion_main};
use rad_core::codec::{
    CompressionConfig, encode_frame, encode_frame_with_compression, peek_raw_frame_id,
    peek_raw_frame_prefix,
};

fn bench_peek(c: &mut Criterion) {
    let mut group = c.benchmark_group("proxy_peek");

    // Small uncompressed frame, like a movement packet payload.
    let small_payload = [7u8; 33];
    let mut small_frame = BytesMut::new();
    encode_frame(0x2A, &small_payload, &mut small_frame).unwrap();
    let small_frame = small_frame.freeze();

    // 1 KiB payload both below and above the compression threshold (256):
    // below threshold the frame uses the `data_len == 0` uncompressed-in-
    // compression path; above it only the zlib prefix is inflated.
    let comp = CompressionConfig::new(256);
    let payload_1kb: Vec<u8> = (0..1024).map(|i| (i % 64) as u8).collect();
    let mut comp_wire = BytesMut::new();
    encode_frame_with_compression(0x27, &payload_1kb, &mut comp_wire, Some(comp.threshold))
        .unwrap();
    let comp_frame = comp_wire.freeze();

    let mut small_comp_wire = BytesMut::new();
    encode_frame_with_compression(0x2C, b"hi", &mut small_comp_wire, Some(comp.threshold)).unwrap();
    let small_comp_frame = small_comp_wire.freeze();

    group.bench_function("id_uncompressed_small", |b| {
        b.iter(|| black_box(peek_raw_frame_id(black_box(&small_frame), None)));
    });

    group.bench_function("id_compressed_1kb", |b| {
        b.iter(|| black_box(peek_raw_frame_id(black_box(&comp_frame), Some(comp))));
    });

    group.bench_function("id_compressed_below_threshold", |b| {
        b.iter(|| black_box(peek_raw_frame_id(black_box(&small_comp_frame), Some(comp))));
    });

    // Prefix sizes used by `proxy/play.rs` inspection paths.
    for (name, max_prefix) in [
        ("prefix16_compressed_1kb", 16usize),
        ("prefix40_compressed_1kb", 40),
        ("prefix256_compressed_1kb", 256),
        ("prefix512_compressed_1kb", 512),
    ] {
        group.bench_function(name, |b| {
            b.iter(|| {
                black_box(peek_raw_frame_prefix(
                    black_box(&comp_frame),
                    Some(comp),
                    black_box(max_prefix),
                ))
            });
        });
    }

    group.bench_function("prefix16_uncompressed_small", |b| {
        b.iter(|| {
            black_box(peek_raw_frame_prefix(
                black_box(&small_frame),
                None,
                black_box(16),
            ))
        });
    });

    group.finish();
}

criterion_group!(benches, bench_peek);
criterion_main!(benches);
