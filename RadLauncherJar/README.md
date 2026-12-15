# RadByte Launcher Jar (starter jar)

A tiny Java starter (`dist/radbyte-launcher.jar`, **under 50 KiB**) for
hosts/panels that can only upload and run a `server.jar`-style file with
`java -jar`. It contains **no native binary**. On first run it downloads the
matching native `rad-server` binary for your OS/arch from
[GitHub Releases](https://github.com/RadByte0/RadByte/releases), verifies it,
caches it, and execs it. Later runs reuse the verified cache.

Implements `docs/plans/CLEAN_ROOM_26_3_SPEC.md` §7.3 **R-D4** (supply-chain
signing detail: §7.2 **R-G8**).

## Panel usage

1. Build (see [Build](#build)) or take `radbyte-launcher.jar` from the release.
2. Upload it as the server jar (e.g. rename to `server.jar`) **only where the
   panel lets you run `java -jar <file>`** with a writable, exec-allowed
   server directory. Panels that run a fixed native/startup command should
   use the native `rad-server` binary directly instead.
3. Start the server as usual (`java -jar server.jar ...`, panel `-Xmx` etc.).
   First start downloads ~10 MB and then boots the native server in the
   same directory (world files land next to the jar).
4. Stop/restart work as with the native binary: the launcher forwards
   SIGTERM/SIGINT to the child (save-and-exit) and exits with the child's
   exit code. Console stdin/stdout/stderr are inherited, so panel consoles
   and `nogui`-style invocations keep working (`nogui` is stripped).

The `-Xmx` panel flag only caps this small launcher JVM's heap. **It does
not limit the native `rad-server` process**, which is a separate process
with its own memory use — set memory limits at the container/panel level,
not via `-Xmx`.

## Requirements

- **Java 8+** to run the starter (any recent LTS, e.g. 21, recommended).
  The optional Ed25519 signature check additionally needs **Java 15+** at
  runtime (see [Security model](#security-model)); checksum-only mode works
  on Java 8+.
- **Network on first run** (and briefly each run, to fetch the small
  `SHA256S` manifest; offline reuse of a verified cache is supported).
- **~10 MB disk** in `.radbyte/bin/<tag>/` inside the server directory.
- **Exec-allowed server directory**: the downloaded binary must be runnable
  from `.radbyte/`. Mounts with `noexec`, filesystems without execute
  permission, or read-only server dirs fail loudly with guidance — move the
  server (including `.radbyte/`) to a local exec-allowed folder.

## Build

No Maven/Gradle and no dependencies — `javac` + `jar` only:

```sh
./build.sh                     # Linux/macOS; honours $RADBYTE_VERSION
# Windows (PowerShell):
.\build.ps1                    # .\build.ps1 -Version 0.17.3
```

The build pins the release version into the jar `MANIFEST.MF`
(`Radbyte-Version`, default `0.17.3` — keep it in sync with the workspace
version in `Cargo.toml`), fails if the jar reaches 50 KiB, and smoke-tests
`java -jar dist/radbyte-launcher.jar --radbyte-help`.

Smoke test without downloading anything:

```sh
java -jar dist/radbyte-launcher.jar --radbyte-help
```

## How it works

1. **Platform detect** from `os.name`/`os.arch` → asset name:
   `rad-server-<x86_64|aarch64>-pc-windows-msvc.exe` (Windows),
   `rad-server-<arch>-apple-darwin` (macOS),
   `rad-server-<arch>-unknown-linux-gnu` with `…-unknown-linux-musl`
   fallback (Linux, chosen via the manifest). Unsupported OS/arch (32-bit,
   FreeBSD, …) is a clear error — use the native binary there.
2. **Download** `SHA256S` (and `SHA256S.sig` when a pubkey is configured)
   from `https://github.com/RadByte0/RadByte/releases/download/<tag>/`,
   verify as below, then parse the `<sha256>  <filename>` lines.
3. **Download** the asset to `.radbyte/bin/<tag>/<asset>.part`, streaming
   SHA-256 while writing; on mismatch the partial file is deleted and the
   launcher refuses to run. On match it atomically moves into place and
   `chmod +x` (POSIX).
4. **Reuse**: if the cached binary's SHA-256 matches the manifest entry it
   is reused without re-downloading (~10 MB saved per restart).

Version resolution, highest precedence first: `--radbyte-version=<tag>`
argument → `$RADBYTE_VERSION` → `radbyte.version` in the bundled
`launcher.properties` → `Radbyte-Version` jar-manifest attribute →
built-in default. Both `0.17.3` and `v0.17.3` are accepted.

## Security model

- **Checksum always**: the binary's SHA-256 must match its `SHA256S`
  manifest entry before it is ever executed, on first download and on
  every cached reuse.
- **Signature when configured (R-G8)**: if an Ed25519 **public key** is
  configured, the launcher also downloads `SHA256S.sig` (raw 64-byte
  Ed25519 signature over the exact `SHA256S` bytes, as produced by
  `rad-tools release sign`) and verifies it with the JDK-only
  `java.security.Signature` `"Ed25519"` API. Verification failure, a
  missing/short signature, or a JRE without Ed25519 (pre-15) **fails
  closed** — it never silently downgrades to checksum-only once a pubkey
  is set. Without a pubkey it prints a checksum-only notice.
  - Configure the pubkey (64-char hex Ed25519 public key) via, highest
    precedence first: `-Dradbyte.sig.pubkey=<hex>`, `$RADBYTE_SIG_PUBKEY`,
    `radbyte.sig.pubkey` in the bundled `launcher.properties`, or the jar
    manifest attribute `Radbyte-Sig-Pubkey`.
  - Embed the release pubkey in the shipped jar (rebuild with it in the
    manifest/properties) **only after the release key ceremony** that
    creates the signing keypair and enables `SHA256S.sig` in CI. Until
    then the launcher runs in checksum-only mode by design.
- Downloads are HTTPS-only to `github.com/RadByte0/RadByte` releases, with
  redirect following, connect/read timeouts, and size caps on the small
  manifest/signature files. The version string is validated before it is
  used in a URL or filesystem path.

## Uninstall

Delete the `.radbyte/` directory in the server folder (downloaded binary,
manifest, and caches). Optionally delete the jar itself. World/server
files next to the jar are untouched.

## Limitations

- Linux asset choice is glibc (`-gnu`) first, musl only via the manifest
  fallback; there is no libc feature-detection beyond that.
- The native process is a child process: panel JVM flags (`-Xmx`,
  `-XX:…`, GC logs) affect only the launcher, not the server.
- Offline restart works only with an already-verified cache (and, in
  pubkey mode, a cached verified `SHA256S.sig`).
- One pinned tag per jar build/env override; updating RadByte means a new
  jar (or `--radbyte-version`), and old tags stay cached under
  `.radbyte/bin/` until deleted.
