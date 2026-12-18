#!/bin/sh
# Upstream Minecraft version check (spec CI4).
#
# Compares the pinned Minecraft version (RadCore MINECRAFT_VERSION) with the
# latest release in Mojang's version manifest. The pin is first mapped through
# scripts/minecraft-version-map.txt (identity by default), then it must be one
# of the manifest's release ids: a pin that upstream does not list at all --
# for example after a version-scheme change -- counts as outdated instead of
# being compared with `sort -V` across unrelated numbering schemes.
#
# When the pin is outdated the script opens or updates a tracking issue (gh,
# when GH_TOKEN is available) and exits non-zero so the nightly job fails
# visibly.
#
# Test hooks (never set in CI):
#   RADBYTE_VERSION_MANIFEST_FILE  read the manifest from this file, not the URL
#   RADBYTE_MINECRAFT_VERSION_MAP  use this pin -> upstream map file
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

manifest_url=${RADBYTE_VERSION_MANIFEST_URL:-https://piston-meta.mojang.com/mc/game/version_manifest_v2.json}
pin_map=${RADBYTE_MINECRAFT_VERSION_MAP:-scripts/minecraft-version-map.txt}
pinned=$(tr -d '\r' < RadCore/src/lib.rs | sed -n 's/^pub const MINECRAFT_VERSION: &str = "\(.*\)";$/\1/p' | head -n 1)
[ -n "$pinned" ] || { echo "version-check: MINECRAFT_VERSION not found" >&2; exit 1; }

if [ -n "${RADBYTE_VERSION_MANIFEST_FILE:-}" ]; then
    json=$(tr -d '\r' < "$RADBYTE_VERSION_MANIFEST_FILE")
else
    json=$(curl --fail --silent --show-error --location --max-time 30 "$manifest_url")
fi

latest=$(printf '%s' "$json" \
    | grep -oE '"latest"[^}]*' \
    | grep -oE '"release"[[:space:]]*:[[:space:]]*"[^"]+"' \
    | sed -E 's/.*"([^"]+)"$/\1/')
[ -n "$latest" ] || { echo "version-check: could not parse the latest release" >&2; exit 1; }

# Every release id in the manifest, one per line. Collapse whitespace first so
# both minified and pretty-printed manifests are handled, then split objects.
releases=$(printf '%s' "$json" \
    | tr '\n\r\t' '   ' \
    | tr '{' '\n' \
    | grep -E '"type"[[:space:]]*:[[:space:]]*"release"' \
    | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' || true)

# Map RadByte's pin onto the upstream id it tracks. The map is
# "<pin> <upstream-id>" per line; anything else is a comment.
tracked=$pinned
if [ -f "$pin_map" ]; then
    mapped=$(tr -d '\r' < "$pin_map" | sed 's/#.*//' \
        | awk -v pin="$pinned" '$1 == pin && $2 != "" { print $2; exit }')
    if [ -n "$mapped" ]; then
        tracked=$mapped
    fi
fi

echo "version-check: pinned=$pinned tracked=$tracked latest=$latest"

reason=""
if ! printf '%s\n' "$releases" | grep -qxF -- "$tracked"; then
    reason="pinned upstream version $tracked is not in the manifest's release list"
elif [ "$(printf '%s\n%s\n' "$tracked" "$latest" | sort -V | tail -n 1)" != "$tracked" ]; then
    reason="upstream released $latest, newer than $tracked"
fi

if [ -z "$reason" ]; then
    echo "version-check: pinned version is current"
    exit 0
fi

title="Upstream Minecraft version ${latest} is available (pinned ${pinned})"
body="The nightly version check found a problem with the Minecraft version pin.
- pinned: \`${pinned}\` (RadCore/src/lib.rs MINECRAFT_VERSION)
- tracked upstream: \`${tracked}\`
- latest release: \`${latest}\` (${manifest_url})
- reason: ${reason}
Review the version pin, regenerate the version package, and update the docs."

if command -v gh >/dev/null 2>&1 && [ -n "${GH_TOKEN:-}" ]; then
    existing=$(gh issue list --state open --limit 100 --json number,title \
        --jq '[.[] | select(.title | startswith("Upstream Minecraft version"))][0].number' 2>/dev/null || true)
    if [ -n "$existing" ] && [ "$existing" != "null" ]; then
        gh issue comment "$existing" --body "$body"
    else
        gh issue create --title "$title" --body "$body"
    fi
else
    echo "version-check: gh/GH_TOKEN unavailable; not opening a tracking issue" >&2
fi

echo "version-check: $reason" >&2
exit 1
