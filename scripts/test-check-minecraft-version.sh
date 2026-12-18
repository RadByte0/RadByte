#!/bin/sh
# Offline test for scripts/check-minecraft-version.sh (spec CI4).
#
# Feeds synthetic manifests through the script's test hooks and proves:
#   (a) a pin that matches the manifest's latest release passes;
#   (b) a newer upstream release fails the check;
#   (c) a pin that is absent from the manifest's release list is outdated;
#   (d) a 1.x manifest is compared like for like through the pin map, so a
#       26.x pin is never compared against 1.x numbers with sort -V.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

pin=$(tr -d '\r' < RadCore/src/lib.rs | sed -n 's/^pub const MINECRAFT_VERSION: &str = "\(.*\)";$/\1/p' | head -n 1)
[ -n "$pin" ] || { echo "FAIL: MINECRAFT_VERSION not found in RadCore/src/lib.rs" >&2; exit 1; }

# write_manifest <latest-release> <release-id>...
write_manifest() {
    latest=$1
    shift
    {
        printf '{"latest": {"release": "%s", "snapshot": "%s"}, "versions": [' "$latest" "$latest"
        sep=
        for id in "$@"; do
            printf '%s{"id": "%s", "type": "release", "url": "https://example.invalid/%s.json"}' "$sep" "$id" "$id"
            sep=', '
        done
        printf ']}\n'
    } > "$tmp/manifest.json"
}

# expect <exit-code> <name>
expect() {
    want=$1
    name=$2
    status=0
    sh scripts/check-minecraft-version.sh >"$tmp/output" 2>&1 || status=$?
    if [ "$status" -ne "$want" ]; then
        echo "FAIL: $name (expected exit $want, got $status)" >&2
        cat "$tmp/output" >&2
        exit 1
    fi
    echo "ok: $name"
}

RADBYTE_VERSION_MANIFEST_FILE="$tmp/manifest.json"
RADBYTE_MINECRAFT_VERSION_MAP="$tmp/map.txt"
GH_TOKEN=
export RADBYTE_VERSION_MANIFEST_FILE RADBYTE_MINECRAFT_VERSION_MAP GH_TOKEN

# The pin tracks 1.21.9 upstream (synthetic map, 1.x manifest).
printf '%s 1.21.9\n' "$pin" > "$tmp/map.txt"

write_manifest 1.21.9 1.21.9 1.21.8
expect 0 "matching pin passes"

write_manifest 1.21.10 1.21.10 1.21.9
expect 1 "newer upstream fails"

printf '%s 1.21.7\n' "$pin" > "$tmp/map.txt"
expect 1 "pin absent from the release list is outdated"

# Identity mapping: upstream uses the same id as the pin.
printf '# identity\n' > "$tmp/map.txt"
write_manifest "$pin" "$pin"
expect 0 "identity pin passes"

write_manifest 99.0 "$pin" 99.0
expect 1 "identity pin older than upstream fails"

echo "all version-check tests passed"
