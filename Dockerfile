# syntax=docker/dockerfile:1
#
# RadByte container images (spec: docs/plans/CLEAN_ROOM_26_3_SPEC.md §7.3, R-D1/R-D2).
#
# Targets (one per binary family member, picked with `docker build --target <name>`):
#   server  -> rad-server  (EXPOSE 25565)
#   proxy   -> rad-proxy   (EXPOSE 25565)
#   limbo   -> rad-limbo   (EXPOSE 25566, the default in RadLimbo/src/config/mod.rs)
#
# Build approach (chosen once, used for every architecture): STATIC musl binaries
# built NATIVELY for the target platform, then copied into a `scratch` final image.
#   * The builder stage deliberately does NOT use `--platform=$BUILDPLATFORM`:
#     BuildKit pulls the builder image for the *target* platform, so on CI
#     (native amd64 + arm64 runners, see .github/workflows/release.yml `docker` job)
#     cargo runs directly on the target CPU with no QEMU emulation. A plain
#     `docker build` on a developer machine likewise builds for the host arch.
#     TARGETARCH (amd64|arm64) selects the matching musl triple below.
#   * Static musl means the scratch final needs no libc/loader files at all:
#     a gnu-dynamic binary could not run in scratch.
#   * No CA bundle is shipped: the binaries use rustls+webpki-roots (workspace
#     `reqwest` `rustls-tls` feature), whose roots are compiled in. Docker still
#     injects /etc/resolv.conf at runtime, so DNS works; TLS verification does
#     not depend on files in the image.
#
# Runtime contract (R-D2):
#   * Unprivileged numeric user (10001:10001), writable owned /data workdir,
#     VOLUME /data for state, STOPSIGNAL SIGTERM (save-and-exit grace in the
#     binaries), exec-form ENTRYPOINT with empty CMD (args pass straight through).
#   * HEALTHCHECK is an honest exec check only: it runs `<binary> --version`
#     (all three binaries print their version and exit before binding a port or
#     touching config -- see RadCore's shared launcher arg parser). Scratch has
#     no shell, so no `CMD-SHELL` variant is possible; this proves the binary
#     executes, NOT that the listener is accepting connections.
#   * rad-server caveat: the host binary loads its Minecraft version package
#     from `<workdir>/versions/` at startup and, on first run, downloads it from
#     the matching GitHub release into /data/versions (RadServer/src/version_install.rs,
#     musl assets exist for both arches). First start therefore needs network
#     access once, or a pre-provisioned versions/ dir bind-mounted into /data.
#     Baking the version package into this image is a deliberate follow-up, not
#     done here: it needs the generated package manifest/registries, which are
#     produced by the release staging tooling rather than by `cargo build`.
#   * rad-limbo similarly uses versions/26.3 registries only if present
#     (RadLimbo/src/main.rs); without them it runs with built-in fallbacks.

# ---- Builder ---------------------------------------------------------------
# Pinned to the workspace toolchain (rust-toolchain.toml: channel "1.100").
# When bumping, pin by digest as well:
#   rust:1.100-slim-bookworm@sha256:<digest-of-record>
FROM rust:1.100-slim-bookworm AS builder

# TARGETARCH is a BuildKit-predefined arg (amd64|arm64); declare it to use it.
ARG TARGETARCH
# Override the repo's rust-toolchain.toml (which also requests the
# wasm32-unknown-unknown target) so local image builds stay minimal/fast.
ENV RUSTUP_TOOLCHAIN=1.100

# musl-tools provides musl-gcc for the C parts of the dependency graph
# (mimalloc-sys, ring); perl is needed by ring's assembly generation.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
        musl-tools build-essential perl pkg-config \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .

# One builder compiles all three binaries once; the per-binary final stages
# below only copy out the artifact they need, so building all three images
# does not recompile the workspace three times.
# The cargo registry cache mount is the only mount: the target dir must stay
# in the layer filesystem because the final stages COPY binaries out of it.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    set -eu; \
    arch="${TARGETARCH:-$(uname -m)}"; \
    case "$arch" in \
        amd64|x86_64)   triple=x86_64-unknown-linux-musl ;; \
        arm64|aarch64)  triple=aarch64-unknown-linux-musl ;; \
        *) echo "unsupported TARGETARCH: $arch" >&2; exit 1 ;; \
    esac; \
    rustup target add "$triple"; \
    export CC=musl-gcc TARGET_CC=musl-gcc; \
    cargo build --release --locked --target "$triple" \
        -p rad-server -p rad-proxy -p rad-limbo; \
    mkdir -p /out/bin /out/data /out/licenses; \
    cp "target/$triple/release/rad-server" /out/bin/rad-server; \
    cp "target/$triple/release/rad-proxy"  /out/bin/rad-proxy; \
    cp "target/$triple/release/rad-limbo"  /out/bin/rad-limbo; \
    cp LICENSE-APACHE LICENSE-MIT NOTICE THIRD_PARTY_NOTICES.md /out/licenses/

# ---- Shared scratch runtime -------------------------------------------------
FROM scratch AS runtime

LABEL org.opencontainers.image.source="https://github.com/RadByte0/RadByte" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

COPY --from=builder --chown=10001:10001 /out/licenses/ /licenses/
COPY --from=builder --chown=10001:10001 /out/data/ /data/

USER 10001:10001
WORKDIR /data
VOLUME ["/data"]
STOPSIGNAL SIGTERM

# ---- rad-server --------------------------------------------------------------
FROM runtime AS server

LABEL org.opencontainers.image.title="radbyte-server" \
      org.opencontainers.image.description="RadByte Minecraft Java server host (rad-server)"

COPY --from=builder /out/bin/rad-server /usr/local/bin/rad-server

EXPOSE 25565/tcp
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/rad-server", "--version"]
ENTRYPOINT ["/usr/local/bin/rad-server"]
CMD []

# ---- rad-proxy ---------------------------------------------------------------
FROM runtime AS proxy

LABEL org.opencontainers.image.title="radbyte-proxy" \
      org.opencontainers.image.description="RadByte L7 Minecraft proxy (rad-proxy)"

COPY --from=builder /out/bin/rad-proxy /usr/local/bin/rad-proxy

EXPOSE 25565/tcp
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/rad-proxy", "--version"]
ENTRYPOINT ["/usr/local/bin/rad-proxy"]
CMD []

# ---- rad-limbo ---------------------------------------------------------------
FROM runtime AS limbo

LABEL org.opencontainers.image.title="radbyte-limbo" \
      org.opencontainers.image.description="RadByte lightweight limbo server (rad-limbo)"

COPY --from=builder /out/bin/rad-limbo /usr/local/bin/rad-limbo

EXPOSE 25566/tcp
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/rad-limbo", "--version"]
ENTRYPOINT ["/usr/local/bin/rad-limbo"]
CMD []
