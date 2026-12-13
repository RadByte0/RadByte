//! Smoke test that dynamically loads the compiled `rad_version_26_3` cdylib
//! via `libloading` (`dlopen` / `LoadLibrary`) to catch static-TLS or symbol
//! resolution regressions (e.g. `cannot allocate memory in static TLS block`
//! on Linux glibc).

use rad_core::version_package::RAD_VERSION_ABI_VERSION;

#[test]
fn dlopen_v26_3_cdylib_loads_cleanly() {
    let Ok(path) = std::env::var("RADBYTE_CDYLIB_PATH") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    assert!(
        path.is_file(),
        "RADBYTE_CDYLIB_PATH does not exist: {}",
        path.display()
    );
    // SAFETY: Loading our own freshly built `rad_version_26_3` cdylib and
    // calling its `extern "C" fn() -> u32` ABI version getter.
    unsafe {
        let lib = libloading::Library::new(&path)
            .unwrap_or_else(|e| panic!("failed to dlopen {}: {e}", path.display()));
        let abi_fn: libloading::Symbol<'_, unsafe extern "C" fn() -> u32> =
            lib.get(b"rad_version_abi_version\0").unwrap_or_else(|e| {
                panic!("missing rad_version_abi_version in {}: {e}", path.display())
            });
        assert_eq!(abi_fn(), RAD_VERSION_ABI_VERSION);
    }
}
