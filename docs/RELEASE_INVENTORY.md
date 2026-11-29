# RadByte Release Inventory (`v0.6.2`, Windows x86_64)

Build profile: `cargo build --workspace --release` (`opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`).

## 1. Staged Binaries (`dist/`)

| Artifact | Size (bytes) | SHA-256 | Role |
|---|---:|---|---|
| `dist/rad-limbo.exe` | 3,711,488 | `354ACD2CD5256B3D73BE2E7D5A9DB6360D939241286703FC24C60438F9C61F59` | Lightweight waiting-room / fallback server (`RadLimbo`) |
| `dist/rad-proxy.exe` | 5,027,840 | `A2995C31D645CB3717445253780B93F007F64F4A463E13BA7D2FC652908FCEED` | Edge proxy & forwarding router (`RadProxy`) |
| `dist/rad-server.exe` | 3,491,328 | `9497EA19F1A574E5EF6C6F486BD95C4BB5DAEAB5865568FCD793F1C007CFAAD2` | Server launcher (`RadServer`) |
| `dist/rad_version_26_3.dll` | 9,048,064 | `BB541F048DFDCBC3E4E737DB4788B3558DD3D46E425A3D5CB5FE15C5AEE600FF` | Minecraft Java `26.3` (protocol `777`) game module |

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
