#!/bin/sh
# Supply-chain policy lint (spec G5).
#
# Enforces the parts of deny.toml that cargo-deny cannot check by itself:
#   * [advisories] yanked stays "deny";
#   * every advisory ignore carries a reason and a revisit trigger.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
file="$root/deny.toml"
[ -f "$file" ] || { echo "deny-ignores: deny.toml is missing" >&2; exit 1; }

grep -qE '^[[:space:]]*yanked[[:space:]]*=[[:space:]]*"deny"' "$file" || {
    echo 'deny-ignores: [advisories] yanked must be "deny"' >&2
    exit 1
}

block=$(awk '/^ignore[[:space:]]*=[[:space:]]*\[/{inside=1} inside{print} inside && /\]/{exit}' "$file")
ids=$(printf '%s\n' "$block" | grep -oE 'RUSTSEC-[0-9]{4}-[0-9]{4}' | wc -l | tr -d ' ')
reasons=$(printf '%s\n' "$block" | grep -oE 'reason[[:space:]]*=' | wc -l | tr -d ' ')
revisits=$(printf '%s\n' "$block" | grep -oiE 'revisit' | wc -l | tr -d ' ')

[ "$ids" -eq "$reasons" ] || {
    echo "deny-ignores: $ids advisory ignore(s) but $reasons reason field(s)" >&2
    exit 1
}
[ "$ids" -eq "$revisits" ] || {
    echo "deny-ignores: every ignore reason needs a revisit trigger ($ids ignores, $revisits triggers)" >&2
    exit 1
}

echo "deny-ignores: ok ($ids advisory ignore(s), all with reason + revisit trigger)"
