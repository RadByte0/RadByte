//! Integration tests for `RadON` compatibility checks, `WorldGenProvider` fallback, and `TickHook`.

use radon::abi::{RadSlice, RadonHeader, check_compatibility};
use radon::prelude::*;

struct OverrideGen;
impl WorldGenProvider for OverrideGen {
    fn generate_chunk(&self, _cx: i32, _cz: i32, blocks: &mut [u16]) -> Flow {
        blocks.fill(42);
        Flow::Edit
    }
}

struct PassThroughGen;
impl WorldGenProvider for PassThroughGen {
    fn generate_chunk(&self, _cx: i32, _cz: i32, _blocks: &mut [u16]) -> Flow {
        Flow::Pass
    }
}

fn generate_with_fallback(provider: &dyn WorldGenProvider, blocks: &mut [u16]) {
    if provider.generate_chunk(0, 0, blocks) == Flow::Pass {
        blocks.fill(1);
    }
}

#[test]
fn compatibility_check_and_worldgen_fallback_work() {
    let header = RadonHeader {
        abi_version: RADON_ABI_VERSION,
        struct_size: std::mem::size_of::<RadonHeader>() as u32,
        target_nodes: targets::SERVER,
        capabilities: targets::SERVER,
        hook_mask: HookMask::WORLDGEN,
        target_os: RadSlice::from_str("linux"),
        target_arch: RadSlice::from_str("x86_64"),
        id: RadSlice::from_str("custom-worldgen"),
        version: RadSlice::from_str("0.1.0"),
    };
    unsafe {
        assert!(
            check_compatibility(&header, targets::SERVER, targets::SERVER, "linux", "x86_64")
                .is_ok()
        );
        assert!(
            check_compatibility(&header, targets::PROXY, targets::PROXY, "linux", "x86_64")
                .is_err()
        );
    }

    let mut overridden = [0u16; 8];
    generate_with_fallback(&OverrideGen, &mut overridden);
    assert_eq!(overridden, [42; 8]);

    let mut fallback = [0u16; 8];
    generate_with_fallback(&PassThroughGen, &mut fallback);
    assert_eq!(fallback, [1; 8]);
}

#[test]
fn radon_package_encode_decode_materialize_and_hooks_work() {
    use radon::abi::package::{PayloadKind, RadonPackage};

    let dir = std::env::temp_dir().join(format!("radon-pkg-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let payload = b"\0asm\x01\0\0\0".to_vec();
    let pkg = RadonPackage {
        format_version: radon::abi::package::RADON_PACKAGE_FORMAT_VERSION_V1,
        abi_version: RADON_ABI_VERSION,
        target_nodes: targets::SERVER,
        capabilities: targets::SERVER,
        payload_kind: PayloadKind::Wasm,
        id: "custom-worldgen".to_owned(),
        version: "0.1.0".to_owned(),
        target_os: std::env::consts::OS.to_owned(),
        target_arch: std::env::consts::ARCH.to_owned(),
        payload: payload.clone(),
        content_sha256: None,
        signature: None,
        signer_key_id: None,
    };

    let radon_path = dir.join("custom-worldgen.radon");
    std::fs::write(&radon_path, pkg.encode()).unwrap();

    let raw = std::fs::read(&radon_path).unwrap();
    let decoded = RadonPackage::decode(&raw).unwrap();
    assert!(
        decoded
            .check_compatibility(
                targets::SERVER,
                targets::SERVER,
                std::env::consts::OS,
                std::env::consts::ARCH,
            )
            .is_ok()
    );

    let materialized = decoded.materialize_payload(&dir.join("cache")).unwrap();
    assert!(materialized.exists());
    assert_eq!(std::fs::read(&materialized).unwrap(), payload);

    struct TestTick(u64);
    impl TickHook for TestTick {
        fn on_tick(&mut self, tick: u64) {
            self.0 = tick;
        }
    }
    let mut tick_hook = TestTick(0);
    tick_hook.on_tick(42);
    assert_eq!(tick_hook.0, 42);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn radon_package_incompatible_target_or_os_is_skipped_cleanly() {
    use radon::abi::package::{PayloadKind, RadonPackage};

    let pkg = RadonPackage {
        format_version: radon::abi::package::RADON_PACKAGE_FORMAT_VERSION_V1,
        abi_version: RADON_ABI_VERSION,
        target_nodes: targets::PROXY,
        capabilities: targets::PROXY,
        payload_kind: PayloadKind::Native,
        id: "proxy-only".to_owned(),
        version: "0.1.0".to_owned(),
        target_os: "wrong-os".to_owned(),
        target_arch: std::env::consts::ARCH.to_owned(),
        payload: vec![1, 2, 3, 4],
        content_sha256: None,
        signature: None,
        signer_key_id: None,
    };

    let decoded = RadonPackage::decode(&pkg.encode()).unwrap();
    assert!(
        decoded
            .check_compatibility(
                targets::SERVER,
                targets::SERVER,
                std::env::consts::OS,
                std::env::consts::ARCH,
            )
            .is_err()
    );
}
