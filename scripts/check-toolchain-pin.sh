#!/bin/sh
# Toolchain single-source gate (spec G1).
#
# rust-toolchain.toml is the only file allowed to name a Rust toolchain
# version. Workflows must install Rust through scripts/rust-toolchain-env.sh
# and pass its outputs to rustup (via dtolnay/rust-toolchain).
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

[ -f rust-toolchain.toml ] || { echo "toolchain-pin: rust-toolchain.toml is missing" >&2; exit 1; }
pins=$(grep -cE '^[[:space:]]*channel[[:space:]]*=' rust-toolchain.toml || true)
[ "$pins" -eq 1 ] || {
    echo "toolchain-pin: rust-toolchain.toml must pin 'channel' exactly once (found $pins)" >&2
    exit 1
}

status=0
for file in .github/workflows/*; do
    [ -f "$file" ] || continue
    # Drop comment lines: prose may mention a version, executable YAML may not.
    body=$(grep -vE '^[[:space:]]*#' "$file" || true)
    hits=$(printf '%s\n' "$body" | grep -nE \
        'toolchain:[[:space:]]*["'"'"']?[0-9]|rust_toolchain|RUSTUP_TOOLCHAIN[[:space:]]*[:=][[:space:]]*["'"'"']?[0-9]|channel[[:space:]]*[:=][[:space:]]*["'"'"']?[0-9]|rust:[0-9]+\.[0-9]+' || true)
    if [ -n "$hits" ]; then
        echo "toolchain-pin: $file names a toolchain version; read rust-toolchain.toml instead:" >&2
        printf '%s\n' "$hits" >&2
        status=1
    fi
    if printf '%s\n' "$body" | grep -q 'dtolnay/rust-toolchain'; then
        if ! printf '%s\n' "$body" | grep -q 'scripts/rust-toolchain-env.sh'; then
            echo "toolchain-pin: $file installs Rust without scripts/rust-toolchain-env.sh" >&2
            status=1
        fi
        if ! printf '%s\n' "$body" | grep -q 'steps\.pin\.outputs\.channel'; then
            echo "toolchain-pin: $file does not pass steps.pin.outputs.channel to rustup" >&2
            status=1
        fi
    fi
done

[ "$status" -eq 0 ] && echo "toolchain-pin: ok (single pin in rust-toolchain.toml)"
exit "$status"
