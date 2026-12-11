# Contributing to RadByte

Thanks for helping. RadByte is a clean-room-inspired reimplementation of Minecraft
server behaviour; contributions must keep it that way.

The full normative policy (allowed sources, clean-room workflow, AI policy,
licensing, gates, review, security) lives in
[docs/PROJECT_RULES.md](docs/PROJECT_RULES.md). This file is the quick version.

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

By submitting a contribution you confirm you have the right to license it under
the terms above.
