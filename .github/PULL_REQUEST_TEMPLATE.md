## Summary

<!-- What does this PR change, and why? Link related issues. -->

## Motivation

<!-- What problem does it solve? Who is affected (players, operators, contributors)? -->

## Affected crates

- [ ] `RadCore`
- [ ] `RadServer`
- [ ] `RadProxy`
- [ ] `RadLimbo`
- [ ] `RadVersions/v26_3`
- [ ] `RadON`
- [ ] `RadBridge`
- [ ] `deploy` / `config`
- [ ] `docs` / CI / build

## Operator or breaking changes

<!-- Anything existing deployments must know: config keys, defaults, wire/protocol
     or file-format changes, removed features, renamed settings.
     Write "None" if there are none. -->

## Checklist

- [ ] `cargo fmt --all -- --check` passes
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings` passes
- [ ] `cargo test --workspace --locked` passes
- [ ] `cargo deny check` passes (advisories, licenses, bans, sources)
- [ ] Clean-room / provenance: no Mojang assets, decompiled or leaked code/data was used; behaviour sources are documented below
- [ ] AI assistance disclosure: none, or "AI-assisted: <what it produced>" (see `docs/PROJECT_RULES.md` §4)
- [ ] DCO sign-off: every commit is signed off with `git commit -s`
- [ ] Commits follow Conventional Commits (`feat:`, `fix:`, `security:`, `perf:`, `refactor:`, `test:`, `docs:`, `build:`, `ci:`, `release:`) and the PR is one logical change (atomic; see `CONTRIBUTING.md`)
- [ ] `CHANGELOG.md` updated under `[Unreleased]` if this changes user-visible behaviour

## Provenance note

<!-- Behaviour/format sources (Wiki page, Mojang JSON, black-box probe, own design),
     AI assistance, third-party code adapted (repo + license). See CONTRIBUTING.md. -->
