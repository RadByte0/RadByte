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
