# RadByte Radon API — Developer Guide

**Radon** is the extension/plugin system for `RadProxy` (and future services within the RadByte ecosystem).
Three radon formats are supported:

1. **Declarative `*.toml` manifests** (in `radons/` or `radonfigs/`) — no programming required.
2. **Cross-platform `*.wasm` modules** (in `radons/`) — a single file works across Windows, Linux, and macOS inside the `wasmi` sandbox.
3. **Native Rust implementations** of the `ProxyRadon` trait.

---

## 1. Declarative `*.toml` Radon (No Code)

File `radons/skyblock-route.toml` (or in `radonfigs/`):

```toml
id = "skyblock-route"
version = "1.0.0"
api_version = 1
target = "proxy"
description = "Route sky.example.com directly to Skyblock"
route_host = "sky.example.com"
route_to = "127.0.0.1:25568"
```

---

## 2. Cross-Platform WASM Radon (`*.wasm`)

The proxy and `RadServer` execute each `.wasm` module within a `wasmi` sandbox with a fuel limit of `WASM_HOOK_FUEL = 100_000` instructions per hook invocation and `StoreLimits` (`16 MiB` linear memory, `10_000` table elements, `4` instances, `2` memories, `4` tables).

### Exports That `.wasm` Can Implement

**`RadProxy` hooks:**
- `radon_on_handshake(protocol_version: i32, server_port: i32, next_state: i32) -> i32`
  - `next_state`: `1` = `Status`, `2` = `Login`, `3` = `Transfer`.
  - Return `1` to reject the connection (`RadonAction::Deny`), or `0` to allow it.
- `radon_on_login(online_players: i32) -> i32`
  - Return `1` to reject the login (`RadonAction::Deny`), or `0` to allow it.

**`RadServer` (`v26_3`) hooks:**
- `radon_on_player_join(entity_id: i32)`
- `radon_on_player_quit(entity_id: i32)`
- `radon_on_player_chat(entity_id: i32) -> i32` (`0` = Allow, `1` = Cancel)
- `radon_on_block_break(x: i32, y: i32, z: i32, state_id: i32) -> i32` (`0` = Allow, `1` = Cancel)
- `radon_on_block_place(x: i32, y: i32, z: i32, state_id: i32) -> i32` (`0` = Allow, `1` = Cancel)
- `radon_on_player_damage(entity_id: i32, amount: f32) -> i32` (`0` = Allow, `1` = Cancel)
- `radon_on_server_tick(tick: i64)`

### Host Functions (namespace `"radbyte"`)
| Function | Availability | Signature | Description |
|---|---|---|---|
| `rad_get_host` | `RadProxy` | `(ptr: i32, max_len: i32) -> i32` | Copies hostname (`Handshake.server_address`) into WASM memory, returns bytes written (or `-1` on error). |
| `rad_get_username` | `RadProxy`, `RadServer` | `(ptr: i32, max_len: i32) -> i32` | Copies player username into WASM memory. |
| `rad_get_ip` | `RadProxy` | `(ptr: i32, max_len: i32) -> i32` | Copies client IP address into WASM memory. |
| `rad_get_config` | `RadProxy`, `RadServer` | `(ptr: i32, max_len: i32) -> i32` | Copies content of `radonfigs/<name>.toml` into WASM memory. |
| `rad_set_deny_reason` | `RadProxy` | `(ptr: i32, len: i32)` | Sets the denial reason text (up to 4096 UTF-8 bytes) shown to the player when returning `1`. |
| `rad_send_chat` | `RadServer` | `(ptr: i32, len: i32)` | Sends a chat message to the player who triggered the event. |
| `rad_broadcast_chat` | `RadServer` | `(ptr: i32, len: i32)` | Sends a chat message to all players on the server. |
| `rad_teleport_player` | `RadServer` | `(x: f64, y: f64, z: f64)` | Teleports player to coordinates `(x, y, z)`. |
| `rad_set_block` | `RadServer` | `(x: i32, y: i32, z: i32, state_id: i32)` | Sets block state at coordinates `(x, y, z)`. |

### Example WASM Radon in Rust (`wasm32-unknown-unknown` via `radon-abi`)

```toml
[dependencies]
radon-abi = { path = "../RadON/abi" }
```

```rust
use radon_abi::wasm;

#[unsafe(no_mangle)]
pub extern "C" fn radon_on_login(_online_players: i32) -> i32 {
    if wasm::username() == "BadBot" {
        wasm::set_deny_reason("Blocked by WASM Radon");
        return wasm::ACTION_DENY;
    }
    wasm::ACTION_CONTINUE
}
```

Building into a single cross-platform file:
```bash
rustup target add wasm32-unknown-unknown
cargo build --target wasm32-unknown-unknown --release
```
Copy `.wasm` into `radons/`, and its configuration (if needed) into `radonfigs/<name>.toml`.

---

## 3. The Shared ABI Crate (`radon-abi`)

The former `RadAPI` crate was removed during the RadON consolidation. Shared
interfaces now live in [`RadON/abi`](../RadON/abi/src/lib.rs) (`radon-abi`),
which is dependency-light and can be compiled into both WASM guests and hosts:
- `radon_abi::wasm` — the `"radbyte"` import module constants and guest-side
  helpers used by the example radons (same ABI/signatures as before).
- `radon_abi::host` — `RadonHost` handle/vtable, capability bitflags,
  `RadonPlugin` lifecycle and the hardened
  `struct_size`/`api_version` validation for native plugins.
- `radon_abi::package` — the `.radon` v2 package format (payload kind,
  SHA-256 digest, Ed25519 signature and signer key id).
- Host-only traits (`ProxyRadon`, `ServerRadon`, `ServerPlayerContext`,
  `ServerCommandAction`, `ServerEventResult`) now live in the respective
  host crates (`RadProxy/src/radon/mod.rs`, `RadVersions/v26_3/src/radon/mod.rs`).

---

## 4. Service Execution Matrix & C-ABI Compatibility

| Service | Radon Execution | Manifest Tracking | Notes |
|---|---|---|---|
| `RadProxy` | Yes (`*.toml` routes, `*.wasm`, native `ProxyRadon`) | Yes | Fuel-metered (`WASM_HOOK_FUEL = 100_000`) & memory-capped (`16 MiB`) `wasmi` sandbox |
| `RadServer` (`v26_3`) | Yes (`*.wasm`, native `ServerRadon`) | Yes | Fuel-metered & memory-capped `wasmi` sandbox; hot-reloadable via `reload` |
| `RadLimbo` | No | Yes (`radons` command) | Lists installed manifests in `radons/` only; does not execute WASM/native hooks |

### C-ABI Exports (`rad_api::ffi`)
For dynamic shared-library loading, `rad-api` exports:
- `rad_api_abi_version() -> u32` (currently `1`)
- `rad_api_supported_versions(out_ptr: *mut u32, cap: usize) -> usize`
- `rad_api_package_version() -> *const c_char`

---

## 5. RadTools `.radon` Packaging Commands

`rad-tools` (from `RadTools/`) provides the operator-side tooling for signed
`.radon` v2 packages:

- `rad-tools radon keygen <signer-id>` — generate an Ed25519 keypair and print
  the public key in the server's `trusted_radon_keys` format
  (`["<signer-id>:<64 hex public key>"]`); the private key seed is secret.
- `rad-tools radon pack <payload> --id <id> --version <v> --kind wasm|native --target-os <os> --target-arch <arch> [--signer-key-id <id> --key-hex|--key-file <key>] [--out <file.radon>]` — build a package; without a key it writes an **unsigned** v2 package and warns.
- `rad-tools radon sign <file.radon> --signer-key-id <id> (--key-hex|--key-file <key>)` — sign in place, upgrading v1 packages to v2.
- `rad-tools radon verify <file.radon> [--trusted-key <id:pubkey-hex> ...]` — show format, id, signer id, content SHA-256 and trust verdict. A signature without a supplied trust key is reported as UNVERIFIED; a content-digest mismatch or failed signature verification exits non-zero.

`.radon` v2 payloads are signed with Ed25519 over the signer key id and a
SHA-256 content digest; hosts validate both the digest and the signature
against `trusted_radon_keys` before loading. Native payloads additionally
require the server opt-in `allow_native_radons = true` (default `false`) and a
matching entry in `trusted_radon_keys`; unsigned or untrusted packages fail
closed. See the [RadByte operations guide](OPERATIONS.md) for release-level
integrity verification.
