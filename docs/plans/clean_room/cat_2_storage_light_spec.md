# Category 2 - Storage & light: clean-room specification

Scope: Anvil region/entities/playerdata/level.dat roundtrip, chunk serialisation, the light
engine (sky/block propagation, incremental relight, light storage, light-update packets),
persistence of entities/containers/one-shot loot, hot-upgrade checkpoints, and save
scheduling/atomicity. Derived by studying the public Apache-2.0 reference server
`soulshale` and the RadByte tree; it contains no code and no reference identifiers.

Priorities: **P0** = data loss, corruption or crash-safety; **P1** = Vanilla compatibility
and gameplay correctness; **P2** = performance, memory or operational robustness.

"Observed" cites RadByte files/lines as they are today; "Required" states the target
behaviour RadByte must implement; "Acceptance" is a deterministic test that must pass.

## 1. Region files and Anvil I/O

| ID | Pri | Observed state (RadByte) | Required behaviour | Acceptance criterion |
|---|---|---|---|---|
| R1 | P0 | `world_core/anvil/region.rs` (`write_subdir_chunk_payload_batch`) already writes payloads to unreferenced sectors, syncs, then commits header entries, syncs again | RadByte must never reuse sectors referenced by the on-disk header before that header's replacement is durable; a crash must leave the previous chunk version readable | Fault-injection test: kill the writer between payload sync and header write; reopen and read the old payload byte-identical; after a full run read the new one |
| R2 | P0 | `region.rs` rejects payloads above 255 sectors; read path has no external-file support | RadByte must support Anvil external chunk files (`c.<x>.<z>.mcc`) for oversized chunks, set the external bit in the compression byte, read them transparently, and delete a stale external file only after the header no longer points to it | Write and reopen a multi-MiB chunk roundtrip; rewrite the slot with a small chunk, sync, then assert the external file is gone and the small chunk reads back |
| R3 | P1 | `region.rs` read path accepts only compression id 2 (zlib) | RadByte must read gzip, zlib, uncompressed and LZ4 Anvil records plus the external bit, and must report an unknown id as a corrupt record without panicking or dropping it | Fixture per compression id decodes to the same NBT; an unknown id yields the corrupt branch and a quarantined raw copy |
| R4 | P1 | `region.rs` `read_exact` of the payload fails when the file ends inside its last sector | RadByte must accept a region file whose final sector is short (Vanilla only pads on a clean close) by zero-filling the missing tail, and must still reject a file short by more than one sector | Truncate a region's last sector mid-payload, reopen and read every record including the last |
| R5 | P1 | `region.rs` read path indexes the header without validating overlaps; the write path already treats all header ranges as taken | RadByte must validate the header on open: entries with start below 2, zero sector count, beyond EOF, or overlapping any other entry are corrupt, must be reported, and their bytes must never be overwritten blindly | Crafted header with two overlapping entries: open reports corruption, raw sectors are quarantined, no write lands inside either range |
| R6 | P1 | No quarantine of unreadable region records | RadByte must copy every record it cannot read or decode to an `unreadable/` folder, named by stream, chunk coordinates and content hash so repeats are stored once, and keep the chunk unloaded | Corrupt one record, attempt the load twice, assert exactly one raw copy exists and the world continues loading other chunks |
| R7 | P2 | `region.rs` batch writer deliberately leaves the timestamp half untouched | RadByte must update each saved chunk's timestamp entry when it commits a record | Save a chunk and assert its 4-byte timestamp changed while unrelated entries did not |
| R8 | P2 | `region.rs` reads one record per call; only an 8 KiB header cache exists | RadByte must coalesce reads of neighbouring records into one positional read and may keep a bounded record cache invalidated by file length and modification time | Instrumented read-count test: N adjacent chunks are fetched in one read; a rewrite invalidates the cache |
| R9 | P2 | No region compaction; interior holes stay forever | RadByte must compact a region file when unreferenced space exceeds a configured fraction by rewriting live chunks into a fresh file, syncing, and renaming it over the old one | Create many holes by rewriting slots, compact, assert every chunk still reads and the file shrank |
| R10 | P2 | Directory sync is best-effort and a no-op on Windows (`region.rs`) | RadByte must document the platform limit and, where the OS supports it, sync the parent directory after creating a region file or subdirectory | Platform-gated test on Unix asserts the directory sync call is made for a newly created region file |

## 2. Chunk serialisation and roundtrip

| ID | Pri | Observed state (RadByte) | Required behaviour | Acceptance criterion |
|---|---|---|---|---|
| C1 | P0 | Production save passes no template (`world/mod.rs:1129`); the exporter builds a fresh root (`anvil/mod.rs` `export_to_vanilla_nbt_window_with`), so structures, fluid ticks, post-processing and other undecoded tags are lost on save | RadByte must keep every chunk tag it does not decode and write it back unchanged, byte-identical, through load and save; only tags whose owning system changed may differ | Fixture chunk with structures, fluid ticks, post-processing, a custom compound and legacy fields: load then save, then compare every preserved tag with the original |
| C2 | P0 | Section tags other than Y, block states, biomes and light are merged only when a template is supplied | RadByte must merge unknown per-section tags back by section Y on every save, including the production path | Fixture section with an unknown list tag roundtrips; sections outside the dimension window are preserved untouched |
| C3 | P0 | Block entities and ticks are kept in the column and written back | RadByte must roundtrip every block-entity and block-tick compound including unknown keys, and must keep their order stable | Compound with unknown fields saved and reloaded equals the input |
| C4 | P1 | `isLightOn` is written from light validity (`anvil/mod.rs:2031`); import reads it | RadByte must trust stored light only when the chunk is marked lit and full; unlit chunks must be relit on first load and saved lit afterwards, and the stored status must not be lowered by relighting | Chunk with `isLightOn=0` and stale light loads, gets recomputed light, and is saved with `isLightOn=1`; a lit full chunk keeps its stored light |
| C5 | P1 | Palette export writes Name/Properties style via the provider tables; import reads both shapes | RadByte must write 26.x palette entries (default state as plain name, others with id and properties) and must read both the current and the older Name/Properties shape | Palette roundtrip fixture per shape maps to the same states |
| C6 | P1 | Heightmaps are recomputed for MOTION_BLOCKING only; other types survive only with a template | RadByte must use stored heightmaps when they are present and valid, recompute all client-sent types when missing or invalid, and keep non-sent stored types untouched | Chunk with valid stored heightmaps keeps them; one with a corrupted array gets recomputed values equal to a fresh scan |
| C7 | P1 | `DataVersion` is read on import but older chunks are decoded as stored | RadByte must run data fixes for chunks older than the server version, refuse chunks newer than it, and preserve the data version through the import metadata | Fixture of two older data versions loads with fixed state ids; a newer version is refused with a clear error |
| C8 | P1 | Import keeps Paper Starlight markers in section extras | RadByte must drop Starlight marker tags on read because they make Paper reject our light; its own light must be plain Vanilla arrays | Section with Starlight markers saved back has none, and Paper-style validation accepts the output |
| C9 | P2 | Vanilla import builds an NBT tree before decoding | RadByte must read a chunk in one streaming pass, mapping each distinct palette entry once, bounded by a decompressed-size cap | Malformed and huge fixtures are rejected at the cap; a profile assertion shows a single pass over the payload |

## 3. level.dat, player data and entities

| ID | Pri | Observed state (RadByte) | Required behaviour | Acceptance criterion |
|---|---|---|---|---|
| L1 | P0 | `world/mod.rs` `LevelMetadata` reads/writes a fixed field set; only `Data`'s existing compound is merged, other root tags are dropped | RadByte must preserve every unknown field of `Data` and every other root tag of `level.dat`, updating only the fields it owns | Real-world fixture: load, save, assert all unowned tags are byte-equivalent and owned fields changed as expected |
| L2 | P0 | `world/mod.rs:302` writes a temp file and renames it, copying the old file to `level.dat_old` first; reads never fall back to the old copy | RadByte must write `level.dat` atomically with a synced temp file and rename, rotate the previous file to `level.dat_old`, read the backup when the main file is missing or damaged, and set the millisecond `LastPlayed` timestamp | Delete/truncate `level.dat` with a valid `level.dat_old`: world opens with the backup's seed; a failed rename leaves the old file intact |
| L3 | P0 | `LevelMetadata` keeps day time, weather and game rules inside `level.dat` | RadByte must keep 26.x world state in `data/<namespace>/<path>.dat` saved-data files, one owner per file, and must never touch files of systems it does not implement, so Vanilla-written data survives | Pre-seed data files for an unimplemented system; run save; the file is byte-identical; day-time/weather files roundtrip through their owners |
| L4 | P0 | `net/persistence.rs` `SavedPlayerData` rebuilds a fresh NBT root on save; unknown player tags are lost | RadByte must read-modify-write each player record, preserving every field it does not own, and must keep stats and advancements JSON as separate records | Player fixture with unknown attributes, effects and ender chest: save after moving, reload, all unowned tags unchanged |
| L5 | P0 | Player writes happen inline under a save mutex (`net/mod.rs` `save_player_data`); failures abort the save | RadByte must queue player writes on the storage writer, guarantee read-your-writes (a read after a queued write sees it), retry failed writes with backoff, and keep a damaged record aside before starting the player anew | Simulated write failure: the read still returns the new value; after the retry succeeds the file matches; a corrupt record is copied and the join succeeds |
| L6 | P1 | Entity records are zlib NBT with DataVersion, Position and Entities (`gameplay/entity.rs`), plus a JSON manifest; payloads are written one at a time | RadByte must store entity chunks as Vanilla does, delete the record when a chunk has no entities left, preserve unknown entity fields, run data fixes on old records, and batch writes through the ordered region writer | Save a chunk with two entities, reload, compare; remove both, save, assert the record is deleted; an old-version fixture is upgraded |
| L7 | P1 | World layout is fixed; `world/migrate.rs` handles legacy layouts | RadByte must support the vanilla dimension layout and the Spigot layout, and adopt one into the other only when the other has no data; it must refuse with a clear error when a dimension exists in both | Layout adoption test moves folders atomically and refuses ambiguity; a second run is a no-op |
| L8 | P2 | No POI region stream | RadByte must persist and reload point-of-interest records per chunk in the `poi/` region stream, deleting empty records | Villager workstation placed, saved, reloaded: POI record present; broken, saved: record removed |

## 4. Light engine and light packets

| ID | Pri | Observed state (RadByte) | Required behaviour | Acceptance criterion |
|---|---|---|---|---|
| G1 | P0 | `world_core/light.rs` computes full column light with sky pass plus increase BFS, opacity and emission tables | RadByte must compute exactly the least fixed point of "source level, or best neighbour minus step cost", where a step costs at least one and more for dampening, downward sky through fully transparent blocks costs nothing, and both blocks' occlusion shapes can stop a step | Deterministic randomized cross-check: the incremental and full engines agree cell by cell with a slow reference BFS on the same 3x3 block area for hundreds of seeded edits |
| G2 | P0 | No per-column sky-source tracking anywhere in RadByte | RadByte must cache each column's lowest sky-light source with the chunk, invalidate a column only when a block at or above that source changes, forget the cache when no neighbour light step needs it, and reuse it across neighbour light steps | Place a block above and below the cached source: only the above edit invalidates; a multi-chunk light run visits each column a bounded number of times |
| G3 | P1 | `light.rs` `relight_chunk_around` does decrease then increase and reports border spills; neighbours are fully recomputed (`world/mod.rs:939`) | RadByte must make the incremental result equal to a full recompute of the 3x3 area around the changed chunk from the sources of its 5x5 area, and must propagate border spills incrementally instead of recomputing whole neighbours | Property test: after each of many edits, incremental light equals reference 5x5 recompute for the centre and eight neighbours |
| G4 | P1 | Light work is synchronous under the world write lock | RadByte must never apply a light result to a chunk that changed after the light inputs were read; conflicting results are recomputed or requeued, and independent updates may run in parallel | Concurrency test interleaves block edits with a pending light job and asserts the final light equals a serial recompute and no stale result is stored |
| G5 | P1 | `ChunkLightStorage` keeps 26 fixed arrays per chunk and always sends every non-zero section | RadByte must store light per layer as absent, uniform or a shared copy-on-write array, keep a layer only when a section within one section of it (also in a neighbouring chunk) holds blocks, and encode absent sky as the data above and absent block as zero | Section next to newly placed blocks gains layers; after all neighbours unload the layer is dropped; packet masks match a hand-computed kept-layer set |
| G6 | P1 | `drain_pending_light_updates` (`world/mod.rs:971`) sends the full stored window, no diff | RadByte must send light updates containing only changed sections, with data and empty masks, and must stamp each chunk's light so a client that received the chunk at that stamp needs no duplicate update | One block edit at a section border: packet masks are exactly the affected sections in the chunk and its neighbour; no second packet for an unchanged chunk |
| G7 | P1 | No light forget/restore when a neighbour unloads or loads | RadByte must forget light layers kept only because of an unloaded neighbour without notifying clients, and restore them when a neighbour loads again, notifying clients of the restored sections | Unload a neighbour: centre light loses exactly the layers it alone justified; reload: the same sections are restored and sent |
| G8 | P1 | No reset-source bookkeeping for loaded chunks | RadByte must mark sky sources as block-derived when a chunk loads with stored light, clear that mark for a column on any block change, and treat a still-marked column as open below its bottom block | Edit a block in a marked column and one in an unmarked column; only the first triggers a sky-source rescan |
| G9 | P2 | Storage has revision counters and a work counter | RadByte must report deterministic work counters (visited cells, changed cells) and heap bytes for light, and must release light buffers on world unload | Counters are identical across two runs of the same edit sequence; after unload heap accounting returns to baseline |

## 5. Containers and one-shot loot

| ID | Pri | Observed state (RadByte) | Required behaviour | Acceptance criterion |
|---|---|---|---|---|
| T1 | P0 | Generated chests carry LootTable and LootTableSeed (`worldgen/vanilla/loot_functions.rs`), but runtime containers persist only slots through `world/containers.rs` JSON, so table/seed are not kept until first open | RadByte must save a container's loot table and seed instead of its stacks until the first open, read, break or hopper extraction; that event must roll deterministically from the seed (or the level random when zero), clear the table, and save the resulting stacks | Generate a chest, save and reload without opening: table and seed intact and the same roll twice. Open once, save and reload: stacks equal the roll, no table remains |
| T2 | P0 | Container state is a custom JSON sidecar with a single dirty flag and revision | RadByte must persist container contents as Vanilla block-entity NBT in their chunk record, keep per-chunk dirty tracking, and delete a block entity when its block is removed | Chest contents survive a save/reload; breaking the chest removes its block entity from the chunk; a mutation marks only that chunk dirty |
| T3 | P1 | Entity manifest records taken one-shot loot sites (`gameplay/entity.rs`) | RadByte must make a one-shot loot site's consumption durable before its items can be duplicated, and must not mark it taken when the save failed | Kill the process after looting but before save: the site is rolled again with the same seed. After a successful save it is never rolled again |
| T4 | P1 | Container save uses a 32 MiB cap and refuses to overwrite unreadable data | RadByte must keep that refusal behaviour for block-entity records: unreadable data blocks overwrite and is reported, never silently replaced | Corrupt chunk block-entity payload: save is refused, original bytes remain |

## 6. Checkpoints and hot upgrade

| ID | Pri | Observed state (RadByte) | Required behaviour | Acceptance criterion |
|---|---|---|---|---|
| H1 | P0 | `world/mod.rs:480` checkpoint stores sections, biomes, dirty flag, revision and LRU order; restore validates magic, counts, flags, duplicates and trailing bytes all-or-nothing | RadByte must keep all-or-nothing restore and must extend the checkpoint to block entities, block ticks, stored light and pending light updates, with a version byte that rejects unknown formats | Roundtrip a world with entities, ticks and light; corrupting any field rejects the whole checkpoint and leaves the live world unchanged |
| H2 | P0 | Checkpoints are produced in memory only | RadByte must write checkpoints atomically (temp file, sync, rename) and must include the revision of every saved record so a stale checkpoint can never overwrite newer region data | Interrupt between temp write and rename: the previous checkpoint is intact; a stale checkpoint is refused by revision |
| H3 | P1 | No player-connection handover | RadByte must support a restart that either hands player connections to the new process or writes a checkpoint at a tick boundary and reconnects players to the restored state, never losing a committed inventory or position | Restart test: a player's committed inventory, position and open-container contents are identical before and after |

## 7. Save scheduling and atomicity

| ID | Pri | Observed state (RadByte) | Required behaviour | Acceptance criterion |
|---|---|---|---|---|
| S1 | P0 | `world/mod.rs:1305` snapshots dirty columns as shared arcs; `mark_chunks_saved` clears dirty only on a matching revision | RadByte must keep snapshot isolation and the revision guard: a chunk mutated during a save stays dirty and is saved again, and a saved snapshot must never observe later mutations | Mutate a chunk between snapshot and mark-saved; assert it remains dirty and the next save writes the newer version |
| S2 | P0 | `net/mod.rs:1664` `save_all` encodes off-lock then writes; a failed write aborts the save and the dirty flags are cleared only after the write returns | RadByte must make the commit the durability point: dirty flags clear only after a successful synced commit, encode failures keep the chunk queued, and disk-full writes are retained and retried instead of dropped | Fault-inject a failed commit: chunk stays dirty and the old record readable; after the retry the new record is on disk and dirty is clear |
| S3 | P1 | Autosave runs every configured tick interval (`net/tick.rs:335`); a save mutex serializes saves | RadByte must run saves between world ticks without blocking the tick thread, coalesce a newer save over an older queued one per record, and honour save-off (skip chunks unless forced) and explicit forced saves | Timing test with a slow storage stub: ticks continue during the save; two queued saves of one chunk produce one write of the newer data |
| S4 | P1 | Save order is players, containers, level.dat, chunks | RadByte must order a save so that dependent state is durable before its referrers: chunk records before entity/POI records, player data before the manifest, level.dat last, and a shutdown must flush all of it before exit | Kill after each stage: reopening never sees a referrer pointing at missing data; clean shutdown reports zero pending writes |
| S5 | P2 | No storage-health reporting or backoff in RadByte | RadByte must expose pending, failed and retrying write counts, apply exponential backoff to retries, and log a single clear transition when storage starts or stops failing | Stub failing then succeeding disk: counters go 0 -> failed > 0 -> 0, with one start and one end log line |

## 8. Cross-cutting acceptance harness

- Every P0 row needs a deterministic test in the owned scope; filesystem fault injection must
  be a test seam, never wall-clock sleeps.
- Roundtrip tests must use checked-in fixtures, one per format variant, and compare
  preserved tags byte-for-byte, not just decoded values.
- Light tests must compare against a slow reference implementation, never against golden
  numbers captured from the engine under test.
- Save tests must assert the on-disk artifact after reopening it, not only in-memory flags.

## 9. Unverifiable items

- Exact Vanilla client parity of light levels inside unkept sections cannot be verified here
  without a real 26.3 client; the reference-based property tests are the proxy.
- Filesystem crash semantics (power loss, torn 4-byte header writes) cannot be reproduced
  deterministically on Windows in CI; the write-ordering test can only inject failures at
  documented points.
- Bit-exact `level.dat` equivalence with a specific Vanilla build depends on the data
  version and cannot be asserted for every field; only unowned-tag preservation is testable.
- Paper's acceptance of our light arrays needs a Paper server run, which is outside this
  pipeline's deterministic gates.

## 10. Review notes: post-review fixes (storage)

Status of the reviewer findings for the Anvil/persistence scope. Tests named here live in
`world_core/anvil/region.rs` (`storage_boundary_tests`), `world_core/anvil/tests.rs` or
`net/persistence.rs`.

1. **P0 `merge_into_nbt` caller**: already fixed by the coordinator in `net/mod.rs` with a
   real-path test; not touched here.
2. **`isLightOn` on re-export (C4)**: the acceptance is split by layer. The anvil layer owns
   "discard untrusted stored light and write the status honestly": `stored_light_is_trusted_only_when_chunk_is_lit_and_full`
   asserts an unlit chunk re-exports as `isLightOn=0` (the pre-relight state), and
   `relit_chunk_saves_as_lit` asserts that once the light engine's result is passed as the
   save-path light override the chunk is saved with `isLightOn=1`. The engine half
   (recompute after load) lives in `world_core/light.rs` + `world/mod.rs`, which are
   coordinator-owned. A trusted lit full chunk keeps `isLightOn=1`; the status is never
   lowered when stored light is present.
3. **LZ4 evidence / fixtures**: checked-in fixtures under `world_core/anvil/fixtures/`
   (`record_payload.raw` plus one record per compression id 1/2/3/4) are decoded by
   `checked_in_compression_fixtures_decode_to_the_same_payload`. They were produced with
   independent encoders (flate2 for gzip/zlib, `lz4_flex` for the raw LZ4 block), not with
   RadByte's decoder. Anvil compression id 4 stores a raw LZ4 *block* (the reference
   implementation uses a block stream, not an LZ4 frame); the fixture exercises real match
   sequences (694 raw bytes compress to 132). No Minecraft jar or server world is available
   in this environment to source a Vanilla-written record.
4. **Silent drops in `read_all_payloads_from_file`**: fixed. Corrupt header entries and
   records that fail to read/decode go through the same `unreadable/` quarantine as the
   single-record path; `full_scan_quarantines_corrupt_records` covers it.
5. **Quarantine of external records**: fixed. `quarantine_record` inspects the stored
   record prefix and, when the external bit is set, also copies `c.<x>.<z>.mcc` under a
   distinct `_external` hash name; `quarantine_copies_the_external_payload_not_only_the_stub`
   asserts the quarantined copy is the full payload.
6. **LZ4 match bound**: fixed. Both literal and match lengths are checked against
   `max_output` before the copy (`lz4_match_is_bounded_by_max_output`).
7. **Re-validating the header on every read**: fixed. The header cache entry now also
   stores the location-table issue list, computed once per cached header; the file length
   the validation used is returned with it. `header_validation_is_cached_with_the_header`
   asserts the cached issue list is shared (`Arc::ptr_eq`) across reads.
8. **External `.mcc` rewrite crash ordering**: fixed. The new payload is written to a
   synced temporary sibling. When an external payload already exists (the on-disk header
   still points at it) the rename is deferred until after the header commit and sync, so a
   crash in between keeps the old payload readable; a fresh external file is published
   before the commit because nothing readable can be replaced.
   `external_rewrite_keeps_old_payload_until_header_commit` injects the existing
   post-payload-sync fault and asserts the old payload is still read back.
9. **R8/R9/R10**:
   - **R8 (read coalescing + record cache)**: deferred (P2). The read API is demand-driven
     per chunk; the only bulk consumer is the recovery scan in `read_all_payloads_from_file`,
     and there is no measured adjacent-record workload to size a record cache. The
     repeated header-validation cost it complained about is now cached (finding 7). A
     coalesced read needs a read-count seam and a cache-invalidation design of its own.
   - **R9 (region compaction)**: deferred (P2). Interior holes are already reused by the
     allocator (`first_free_run`), so the practical cost is bounded file growth. Compaction
     needs a configured hole-fraction owner (no storage config defines one yet) and a
     crash-safe rewrite/rename protocol concurrent with open readers and the header
     cache; that is a separate storage design, not a drive-by change.
   - **R10 (directory sync)**: implemented/tested as far as the platform allows.
     `sync_dir_best_effort` is instrumented in tests and
     `creating_a_region_file_syncs_its_directories_on_unix` (Unix-gated; it does not
     compile on Windows) asserts the sync happens for a newly created region file. On
     Windows a directory cannot be opened through `std`, which is the documented
     platform limit.

