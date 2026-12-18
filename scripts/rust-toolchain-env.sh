#!/bin/sh
# Emit the Rust toolchain pin from rust-toolchain.toml as GitHub Actions
# step outputs, so workflows never repeat a toolchain version. A bump is a
# one-file change: edit rust-toolchain.toml only.
#
# Outputs (written to $GITHUB_OUTPUT when it is set): channel, components,
# targets. Locally it prints the same key=value lines on stdout.
#
# Workflow usage:
#   - name: Read toolchain pin
#     id: pin
#     shell: bash
#     run: bash scripts/rust-toolchain-env.sh
#   - uses: dtolnay/rust-toolchain@<sha> # stable
#     with:
#       toolchain: ${{ steps.pin.outputs.channel }}
#       components: ${{ steps.pin.outputs.components }}
#       targets: ${{ steps.pin.outputs.targets }}
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
file="$root/rust-toolchain.toml"

[ -f "$file" ] || { echo "rust-toolchain-env: missing $file" >&2; exit 1; }

field() {
    # $1 = TOML key. Prints a bare string or a comma-joined inline array.
    line=$(grep -E "^[[:space:]]*$1[[:space:]]*=" "$file" | head -n 1 || true)
    [ -n "$line" ] || { echo "rust-toolchain-env: '$1' is not set in rust-toolchain.toml" >&2; exit 1; }
    value=${line#*=}
    value=$(printf '%s' "$value" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
    case "$value" in
        \"*\")
            value=${value#\"}
            value=${value%\"}
            ;;
        \[*\])
            value=${value#\[}
            value=${value%\]}
            value=$(printf '%s' "$value" | sed 's/["[:space:]]//g')
            ;;
        *)
            echo "rust-toolchain-env: unsupported TOML value for '$1': $value" >&2
            exit 1
            ;;
    esac
    printf '%s' "$value"
}

channel=$(field channel)
components=$(field components)
targets=$(field targets)

emit() {
    printf '%s\n' "$1"
    if [ -n "${GITHUB_OUTPUT:-}" ]; then
        printf '%s\n' "$1" >> "$GITHUB_OUTPUT"
    fi
}

emit "channel=$channel"
emit "components=$components"
emit "targets=$targets"
