# Security Policy

## Supported versions

| Version | Supported |
|---|---|
| `0.17.x` | ✅ (current release line) |
| `0.16.x` | ✅ security fixes only, at maintainer discretion |
| older | ❌ please upgrade |

## Reporting a vulnerability

Please report security vulnerabilities **privately** through GitHub Security
Advisories:

<https://github.com/RadByte0/RadByte/security/advisories/new>

Do **not** open a public issue, pull request, or discussion for a suspected
vulnerability, and do not include exploit details in public channels.

Please include, as far as you can:

- affected component (`RadProxy`, `RadServer`, `RadVersions/v26_3`, `RadLimbo`, `RadON`, `RadBridge`, `RadTools`) and version/tag;
- a description of the issue and its impact;
- minimal reproduction steps, and proof-of-concept code or packets if you have them (attach privately in the advisory);
- any suggested fix, if you have one.

## Disclosure policy

- We follow **coordinated disclosure**: we will work with you privately on a
  fix, then publish the advisory and the fixed release together.
- Acknowledgement is best-effort within a few days; timelines depend on the
  single-maintainer project size and the severity/complexity of the issue.
- Please give us a reasonable window to ship a fix before any public
  disclosure of details. We will credit reporters in the advisory unless they
  prefer to remain anonymous.
- After a fixed release is available, the advisory (with credit and impact)
  and the fix commits become public.

## Scope notes

In scope: authentication/authorization bypasses, remote code execution,
sandbox escapes from WASM radons, data corruption or loss in world/player
storage, denial of service reachable by unauthenticated or authenticated
remote clients, update-channel integrity issues, and secret exposure.

Out of scope: issues that require local shell/file access to the server host
(already full compromise), denial of service that merely consumes the
resources an operator configured (see `docs/OPERATING_LIMITS.md` for the
enforced bounds), and vulnerabilities in third-party dependencies that are
already fixed upstream (please still report them — dependency updates are
welcome PRs; `cargo deny check` runs in CI).

This project adheres to the provenance rules in `docs/PROJECT_RULES.md`:
please do not attach decompiled Minecraft code or game assets to a report.
Probe artifacts can be described instead of attached.
