# Third-Party Notices & Open-Source Attribution

This file records third-party open-source projects, crates, and permissively licensed references used or consulted by **RadByte**.

## Policy
- **Permissive licenses only** (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`) may be adapted or depended upon without altering RadByte's licensing posture.
- **Copyleft projects** (e.g., `GPL-3.0` such as `Pumpkin-MC/Pumpkin`, or `AGPL-3.0` such as `Steel-Foundation/SteelMC`) are **not** copied into RadByte.
- Any code adapted from a permissively licensed external repository must be logged below with its repository URL, license, and adapted scope.

---

## Direct Rust Ecosystem Crates (via `Cargo.toml`)
RadByte depends on standard Rust crates under `MIT` / `Apache-2.0` / `BSD` licenses, including:
- `tokio` (`MIT`) — async runtime and networking
- `bytes` (`MIT`) — zero-copy network buffers
- `fastnbt` (`MIT`, `https://github.com/owengage/fastnbt`) — Minecraft NBT serialization/deserialization compatibility
- `flate2` (`MIT OR Apache-2.0`) — zlib/gzip compression for protocol frames and Anvil `.mca` regions
- `wasmi` (`MIT OR Apache-2.0`) — fuel-metered WebAssembly sandbox for Radon plugins
- `serde`, `serde_json`, `toml` (`MIT OR Apache-2.0`) — configuration and version-package data parsing
- `aes`, `cfb8`, `rsa`, `sha1`, `sha2`, `hmac` (`MIT OR Apache-2.0`) — Minecraft protocol encryption and Velocity Modern Forwarding

---

## Permissively Licensed Minecraft Reference Projects
When protocol layouts, data-driven schemas, or algorithms (such as A* grid pathfinding or inventory/workstation rules) are cross-referenced against clean-room `MIT`-licensed Rust Minecraft projects, attribution is recorded here:

- **Valence** — `https://github.com/valence-rs/valence` (`MIT License` for source code)
- **Azalea** — `https://github.com/azalea-rs/azalea` (`MIT License` for core crates)
- **FerrumC** — `https://github.com/ferrumc-rs/ferrumc` (`MIT License`)

### MIT License Notice
```text
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
