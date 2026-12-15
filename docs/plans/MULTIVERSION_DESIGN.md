# Multi-version design (Wave 18+)

Status: skeleton landed (`RadVersions/v26_4`, plain lib over `rad-world`).
Production remains 26.3 (`rad-version-26-3` cdylib, protocol 777).

## Layering

```text
RadServer / RadProxy / RadLimbo            (shells, protocol negotiation)
        │
        ├── rad-version-26-3  (cdylib)     protocol 777, production
        ├── rad-version-26-4  (skeleton)   protocol 778, target
        └── rad-world                      anvil / light / worldgen types
                    │
                rad-core                   wire protocol, registries, NBT
```

- `rad-world` holds version-independent world infrastructure (Anvil
  roundtrip, chunk light storage/BFS). Worldgen extraction into
  `rad-world::worldgen` is still blocked by `Version26_3Registries`-typed
  oracle/loot helpers and interleaved gameplay tests (Wave 16 report) —
  that rewrite is the first step before 26.4 worldgen can reuse it.
- Version packages own: packet ID tables, registry pins (from Mojang
  `--reports` via the Wave 11 provenance pipeline), gameplay/entity
  behaviour deltas, and golden parity suites.

## Server side

`RadServer` already loads the version package for the negotiated
protocol (`version_install.rs` downloads the matching release asset).
Adding 26.4 = publish `rad-version-26-4` as a cdylib asset with the
same `local_dynamic_tls` mimalloc contract, add its `versions/26.4/`
package dir, and register protocol 778 in the loader table. No shell
changes should be needed beyond the table entry.

## Proxy side

RadProxy is currently 777-oriented:

- `ProtocolReconnectIds::for_version` already returns `Option` per
  protocol — adding a 778 table is the extension point; unknown
  protocols safely fall back to `fast_reconfigure`.
- The seamless-reconnect transcript hash is protocol-scoped
  (`ConfigTranscript.protocol`), so cross-version backend switches
  already refuse silent replay.
- Play-state forwarding is mostly raw-frame pass-through; per-version
  translation (packet ID remapping) belongs in `play/` pumps behind
  the existing peek/decode seam, gated by the client's protocol.

## Roadmap to a real 26.4 package

1. Extract worldgen to `rad-world` (oracle → `RegistryProvider` trait,
   loot helper signature, test relocation) — Wave 16 follow-up.
2. Generate 26.4 pins from Mojang `--reports` (protocol/data versions,
   packet IDs, registries, tags) via the provenance plan-A pipeline.
3. Implement packet surface deltas 777 → 778 in `rad-core` + package.
4. Golden parity suites (fast tier in CI, bulk nightly) per R-B8.
5. Flip `rad-version-26-4` to cdylib, run `dlopen_smoke`, publish;
   only then consider making 26.4 the default server version.
