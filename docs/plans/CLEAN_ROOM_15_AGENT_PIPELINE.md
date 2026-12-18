# Clean-room 15-agent pipeline (5 categories × reader/writer/reviewer)

Status: active plan. Reference studied: public `hthoene/soulshale`
(Apache-2.0). RadByte is `MIT OR Apache-2.0`; the pipeline keeps our
implementation independent even though reading is licensed.

## Why 3 phases, not 15 simultaneous agents

A strict clean-room chain is `Reader → Writer → Reviewer`: the writer
must not start before the reader's spec exists, and the reviewer needs
the writer's diff. The 15 agents therefore run as **three sequential
phases of five parallel agents** (one per category):

| Phase | Agents (parallel) | Input | Output |
|---|---|---|---|
| A | 5 readers | soulshale code (read-only) + RadByte tree | `docs/plans/clean_room/cat_<n>_spec.md` |
| B | 5 writers | spec file + RadByte tree (never soulshale, never reader logs) | code in the category's owned paths |
| C | 5 reviewers | spec + `git diff` of the category | review report; approve or send back to B |

Total 15 agents, 5 concurrent, per user requirement.

## Categories and file ownership (writer phase)

| # | Category | Owned paths (writer) | Spec file |
|---|---|---|---|
| 1 | Worldgen: terrain, structures, features, carvers | `RadVersions/v26_3/src/world_core/worldgen/**` | `cat_1_worldgen_spec.md` |
| 2 | Storage & light: Anvil, level.dat, light, persistence | `RadVersions/v26_3/src/world_core/anvil/**`, `RadVersions/v26_3/src/world/sim/lighting_and_growth.rs`, `RadVersions/v26_3/src/net/persistence.rs` | `cat_2_storage_light_spec.md` |
| 3 | Survival gameplay: mobs/AI, redstone, recipes, bosses | `RadVersions/v26_3/src/gameplay/**` | `cat_3_survival_spec.md` |
| 4 | Protocol & net: packets, reconnect, proxy, multiversion | `RadCore/src/packet/**`, `RadVersions/v26_3/src/net/**` (except persistence.rs), `RadProxy/**` | `cat_4_protocol_net_spec.md` |
| 5 | Ops: gates, deploy, benchmarks | root gate files, `Dockerfile`, `scripts/**`, `RadLauncherJar/**`, `docs/BENCHMARKS.md` | `cat_5_ops_spec.md` |

Shared files (`world/mod.rs`, `net/mod.rs`, `net/tick.rs`, root
`Cargo.toml`) are coordinator-owned: writers report needed changes
instead of editing them.

## Isolation rules

- **Reader** may read soulshale `.rs` files (via `gh api`, read-only)
  and the RadByte tree. It writes ONLY its spec file, and the spec must
  contain requirements, invariants, data formats and acceptance
  criteria — never code blocks, never private type/function names,
  never copied comments. It phrases everything as "RadByte must …".
- **Writer** receives ONLY its spec file + the RadByte repo. It must
  never access soulshale (no `gh` on that repo, no copied snippets),
  and never sees reader logs or raw code extracts.
- **Reviewer** receives spec + diff. It audits: (a) behaviour matches
  spec, (b) no soulshale identifiers/strings/code shapes leaked,
  (c) `docs/PROJECT_RULES.md` (DCO, Conventional Commits, no weakened
  tests, no flaky timers), (d) ownership respected, (e) tests and
  `clippy -D warnings` green in owned scope. It returns
  approve / request-changes with a checklist.

## Gates

- After A: coordinator runs a leak scan over the 5 spec files (no
  `soulshale` identifiers beyond the repo name, no code fences with
  Rust source), then starts B.
- After B: coordinator runs the full workspace gate (`fmt`, `clippy`,
  `test`, `deny`, `audit unsafe-baseline`, `bench --no-run`) before C.
- After C: per category, approved diffs are committed atomically
  (`git commit -s`, no push) by the coordinator.

## Failure policy

- Quota/limit failures: retry the failed agent alone; the phase gate
  does not pass until all five categories have an artefact.
- Reviewer request-changes: relaunch only that category's writer with
  the review checklist; other categories proceed.
