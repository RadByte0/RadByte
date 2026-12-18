#!/bin/sh
# Pre-push gate (spec G8): the same fast gates CI runs, in order, stopping
# at the first failure. See also docs/ARCHITECTURE.md ("Operations").
#
# Usage: sh scripts/pre-push.sh
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

stage() {
    printf '\n==> %s\n' "$*"
    "$@"
}

stage cargo fmt --all -- --check
stage cargo clippy --workspace --all-targets --locked -- -D warnings

if cargo nextest --version >/dev/null 2>&1; then
    stage cargo nextest run --workspace --locked --profile ci
else
    echo "==> cargo-nextest not installed; using cargo test" >&2
    stage cargo test --workspace --locked
fi

stage cargo run --locked -p rad-tools -- audit unsafe-baseline
stage sh scripts/check-provenance.sh
stage sh scripts/check-toolchain-pin.sh
stage sh scripts/check-workflow-pins.sh
stage sh scripts/test-check-minecraft-version.sh
stage sh scripts/check-deny-ignores.sh
