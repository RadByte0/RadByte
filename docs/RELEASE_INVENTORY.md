# RadByte Release Inventory (`v0.6.1`, Windows x86_64)

Build profile: `cargo build --workspace --release` (`opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`).

## 1. Staged Binaries (`dist/`)

| Artifact | Size (bytes) | SHA-256 | Role |
|---|---:|---|---|
| `dist/rad-limbo.exe` | 3,711,488 | `867A43C2FA3774A1E16AAC1F256CE0F3A25B4A01BD6DC27D8380E3C58AA1CEE8` | Lightweight waiting-room / fallback server (`RadLimbo`) |
| `dist/rad-proxy.exe` | 5,027,840 | `25419D7634C2C6092A302333B5FFD8BE83AE88254A94D8FFACAD315B894AA925` | Edge proxy & forwarding router (`RadProxy`) |
| `dist/rad-server.exe` | 3,490,816 | `D379FE35685CE2CFD00304A8418F389D579EEEED33161066266B074B3ABF471D` | Server launcher (`RadServer`) |
| `dist/rad_version_26_3.dll` | 9,014,784 | `0FBDE283962FB4A429532BAB316E1731869378EE4D407B0947199C22453C91FA` | Minecraft Java `26.3` (protocol `777`) game module |

## 2. Operations Scripts (`dist/scripts/`)

| Script | Size (bytes) | Purpose |
|---|---:|---|
| `dist/scripts/Backup-RadByte.ps1` | 2,917 | World & config backup script |
| `dist/scripts/Start-RadByte.ps1` | 6,102 | Service startup helper |
| `dist/scripts/Stop-RadByte.ps1` | 2,285 | Graceful stop helper |
| `dist/scripts/Test-RadByte.ps1` | 21,392 | End-to-end smoke test script |

## 3. Provenance & Redistribution Notes

- See `docs/PROVENANCE_CLEAN_ROOM.md` for the full technical provenance audit.
- `RadCore/data/mc777/{blocks,items,entities,menus}.json` and `RadCore/src/packet/configuration_static_tags.rs` remain flagged for legal/redistribution review prior to public binary/source redistribution; `Paper-26.3/` and `versions/` are excluded from source control via `.gitignore`.
