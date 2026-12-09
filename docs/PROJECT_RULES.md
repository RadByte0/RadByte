# RadByte Project Rules

Normative rules for code, data, assets and contributions. They consolidate the
policy already scattered across `CONTRIBUTING.md`, `docs/PROVENANCE_CLEAN_ROOM.md`,
`docs/legal/` and `THIRD_PARTY_NOTICES.md`.

This is an engineering policy, not legal advice. Questions about the Minecraft
EULA, the Usage Guidelines or trademarks need a qualified lawyer.

## 1. Non-negotiables

1. **Own implementation.** Behaviour is reimplemented from specifications and
   observation, not copied from decompiled or leaked sources.
2. **No Minecraft game assets in the repository.** No client/server jars,
   textures, sounds, languages, worlds, region files or extracted vanilla data.
   Version data lives in the user's own installation and is read at runtime.
3. **License compliance.** Every dependency and adapted snippet must be
   permissively licensed and attributed (see `THIRD_PARTY_NOTICES.md`).
4. **No questionable sources.** If provenance is unknown, do not import it.
5. **Disclose provenance.** Every non-trivial contribution states where its
   behaviour, format or data came from.

## 2. Allowed and forbidden sources

| Allowed | Forbidden |
|---|---|
| Minecraft Wiki and other public documentation | Decompiled Minecraft code (Vineflower, CFR, Procyon, ...) |
| Mojang-published reports, JSON data and packet dumps | MCP/Yarn/Mojmap-renamed sources, leaked source trees |
| Black-box observation of a legally acquired server jar | Copying code from other server implementations without a compatible license |
| Your own reasoning, experiments and tests | GPL/AGPL code or data copied into MIT/Apache code |
| Permissively licensed open-source projects **for concepts only**, logged in `THIRD_PARTY_NOTICES.md` | Any Minecraft asset, jar, world, texture or sound |
| User-supplied version packages at runtime | UMPK or other unverified registry dumps |

Consulting a permissively licensed project is allowed only to understand an
idea; code, tables and non-trivial structure must be written independently and
the consultation recorded. Copyleft projects are never copied from.

## 3. Clean-room workflow

- **Specifier / analyst (dirty room):** works read-only against the black-box
  server, public JSON and the Wiki. Produces behavioural specifications, probe
  evidence and test cases - never Java source, bytecode or decompiled snippets.
- **Implementer (clean room):** writes Rust only from the specification and the
  repository's own code, without access to Minecraft bytecode or decompiled
  sources.
- **Reviewer:** independent pass over the resulting diff (see `CONTRIBUTING.md`).
- Probe artifacts (worlds, dumps, analysis scripts) stay outside the repository
  in temporary storage or are documented without shipping the game data.

## 4. AI-assisted contributions

AI tools (including this assistant) are allowed, with these rules:

1. Disclose AI assistance in the pull request or commit message, naming which
   parts were produced with it.
2. A human contributor remains responsible for correctness, licensing and
   provenance of everything submitted.
3. AI output must not reproduce verbatim third-party code or data. If it looks
   copied, stop, identify the source and either rewrite it independently or
   attribute it under a compatible license.
4. AI-generated code must pass the same gates and review as human code. No
   exception for "the model wrote it".

## 5. Data and assets

- Runtime data (registries, datapacks, structure templates) is read from the
  user's `versions/<version>/` installation; `versions/`, `*.jar`, `*.mca` and
  worlds are git-ignored and a CI job rejects them if they ever become tracked.
- Generated Rust tables derived from user data must carry a provenance header
  and must not be redistributed separately.
- The `NOTICE` file and the official Minecraft disclaimer stay in the README and
  release assets.

## 6. Licensing and provenance

- Outbound license: `MIT OR Apache-2.0` (`LICENSE-MIT`, `LICENSE-APACHE`).
- Inbound license: contributions are accepted under the same terms.
- **DCO:** every commit is signed off (`git commit -s`).
- Third-party code must be listed in `THIRD_PARTY_NOTICES.md` with URL,
  license and adapted scope.
- The provenance register (`docs/PROVENANCE_CLEAN_ROOM.md`,
  `docs/legal/`) must be updated when data sources change.
- Releases ship the license and notice files (the release stager copies them).

## 7. Quality gates

Before a change is merged:

- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace --locked`
- Worldgen changes also report the oracle before/after
  (`rad-tools oracle-worldgen ...`) and must not silently regress it.
- New block-state behaviour gets a golden fixture under
  `RadVersions/v26_3/tests/fixtures/block_state_oracle/`.
- Timing-sensitive tests must not assume a fixed wall-clock budget on CI
  (use profile-aware bounds).

## 8. Review

- Non-trivial changes get an independent review (fresh context) before merge.
- Findings are triaged as confirmed / rejected / undecidable; confirmed ones are
  fixed or explicitly deferred with a reason.
- Reviewers check provenance, not only correctness: no copied code, no assets,
  no undeclared data sources.

## 9. Security

- Never commit secrets, tokens or private keys; `MODRINTH_TOKEN`,
  `GITHUB_TOKEN` etc. live in CI secrets only.
- Report vulnerabilities privately to the maintainer rather than in a public
  issue.
- Dependencies are kept current; `cargo audit`-style review is expected before
  releases.

## 10. Community

Be respectful and constructive. Harassment, discrimination or personal attacks
are not tolerated in issues, pull requests or release channels.

## 11. Enforcement

Maintainers may reject contributions that violate these rules. CI guards
(formatting, clippy, tests, tracked-game-data) enforce the mechanical parts;
provenance and licensing are enforced by review. Repeated violations end
contributor access.

## 12. Adaptation checklist

When this policy changes, keep these files consistent:

- [ ] `CONTRIBUTING.md` (short version + link here)
- [ ] `THIRD_PARTY_NOTICES.md`
- [ ] `docs/PROVENANCE_CLEAN_ROOM.md`
- [ ] `docs/legal/CURRENT_STATUS_*.md`
- [ ] `README.md` disclaimer
- [ ] `NOTICE`, `LICENSE-MIT`, `LICENSE-APACHE`, `RadBridge` license metadata
- [ ] `.github/workflows/ci.yml` guards

## 13. Known gaps

These are documented, not solved: carver geometry, exact feature RNG, bandlands
per-seed tables, `ore_vein` evaluation, a full packet-ID audit against a real
client, independent clean-room audit, legal review, and per-file provenance of
past AI-assisted contributions.
