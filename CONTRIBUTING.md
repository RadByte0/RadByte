# Contributing to RadByte

Thanks for helping. RadByte is a clean-room-inspired reimplementation of Minecraft
server behaviour; contributions must keep it that way.

The full normative policy (allowed sources, clean-room workflow, AI policy,
licensing, gates, review, security) lives in
[docs/PROJECT_RULES.md](docs/PROJECT_RULES.md). This file is the quick version.

By participating you agree to the [Code of Conduct](CODE_OF_CONDUCT.md).
Security vulnerabilities are reported privately — see [SECURITY.md](SECURITY.md),
never in a public issue. User-visible changes go in [CHANGELOG.md](CHANGELOG.md).

## Ground rules

1. **No decompiled or leaked Minecraft code, assets or data.** Work from the
   public Minecraft Wiki, Mojang's published reports/JSON, black-box observation
   of a legally acquired server jar, and your own reasoning. Do not paste
   decompiled Java, MCP/Yarn sources, or Minecraft textures/sounds/worlds.
2. **No game assets in the repository.** Client/server jars, `.mca` worlds,
   textures and sounds must stay out of git; CI rejects tracked `versions/`,
   `.mca` files and the server jar.
3. **License:** contributions are accepted under `MIT OR Apache-2.0`
   (see `LICENSE-MIT`, `LICENSE-APACHE`).
4. **Developer Certificate of Origin (DCO):** sign off every commit
   (`git commit -s`) to certify you wrote the change or have the right to
   submit it. The sign-off is a statement of provenance, not a copyright
   transfer.

## Commits and pull requests

Use [Conventional Commits](https://www.conventionalcommits.org/):
`<type>: <summary>` (scope optional, e.g. `fix(proxy): ...`). Allowed types:

`feat`, `fix`, `security`, `perf`, `refactor`, `test`, `docs`, `build`, `ci`, `release`

- **Atomic commits:** one logical change per commit. Do not mix refactoring
  with behaviour changes, or unrelated fixes, in a single commit — the
  project's history is built from small, separately reviewable steps.
- **Atomic pull requests:** one topic per PR; keep the diff reviewable and
  the description filled in (the PR template has the required sections).
- **Sign off every commit** with `git commit -s` (DCO, ground rule 4 above).
- Summaries use the imperative mood and stay on one line; put the *why* in
  the commit body when it is not obvious from the diff.

Further reading: [docs/PROJECT_RULES.md](docs/PROJECT_RULES.md) (normative
policy), [SECURITY.md](SECURITY.md) (vulnerability reporting),
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) (community standards).

## Provenance disclosure for contributions

Include a short provenance note in the pull request (or commit message body):

- source of the behaviour/format you implemented (Wiki page, JSON report,
  black-box probe, your own design);
- whether an AI assistant helped and which parts it produced;
- any third-party code you adapted (repository, license, scope).

This keeps the audit trail in `docs/PROVENANCE_CLEAN_ROOM.md` and
`docs/legal/` current.

## Before opening a pull request

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `cargo test --workspace --locked`
- `cargo deny check` (advisories, licenses, bans, sources)

By submitting a contribution you confirm you have the right to license it under
the terms above.
