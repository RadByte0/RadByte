#!/bin/sh
# Provenance gate (spec G4).
#
# Checks, in order:
#   1. provenance.toml has a schema version, an audit date and one complete
#      set of required fields per [[artifact]] entry.
#   2. No Minecraft runtime data is tracked in git (versions/, *.jar, *.mca).
#   3. No compile-time embedding of game data (include_str!/include_bytes!/
#      include! in Rust sources).
#   4. No foreign licence headers or decompiler markers in Rust sources.
#   5. Every tracked data file is listed in the manifest, exactly or through
#      a directory prefix.
#
# Read-only; needs git and the workspace tree. Exits non-zero on the first
# violation with the offending paths printed.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

fail() {
    printf 'provenance: %s\n' "$*" >&2
    exit 1
}

# --- 1. manifest schema -----------------------------------------------------
[ -f provenance.toml ] || fail "provenance.toml is missing"
grep -qE '^schema_version[[:space:]]*=[[:space:]]*[0-9]+' provenance.toml \
    || fail "provenance.toml has no schema_version"
grep -qE '^audit_date[[:space:]]*=[[:space:]]*"' provenance.toml \
    || fail "provenance.toml has no audit_date"

entries=$(grep -cE '^\[\[artifact\]\]' provenance.toml || true)
[ "$entries" -gt 0 ] || fail "provenance.toml has no [[artifact]] entries"
for key in path kind sha256 status replacement_plan; do
    count=$(grep -cE "^${key}[[:space:]]*=" provenance.toml || true)
    [ "$count" -eq "$entries" ] \
        || fail "provenance.toml: $count '$key' fields for $entries artifacts"
done

# --- 2. tracked runtime data ------------------------------------------------
bad=$(git ls-files | grep -E '(^|/)versions/|\.mca$|\.jar$' || true)
[ -z "$bad" ] || fail "Minecraft runtime data must not be tracked:
$bad"

# --- 3. compile-time embedding ---------------------------------------------
embedded=$(git grep -nE 'include_(str|bytes)!|include!' -- '*.rs' || true)
[ -z "$embedded" ] || fail "compile-time embedding in Rust sources:
$embedded"

# --- 4. foreign headers / decompiler markers --------------------------------
# RadTools/src/provenance.rs is the marker scanner itself (its pattern table
# contains these words). Clean-room comments that state nothing was
# decompiled are fine, so only strong markers are rejected.
foreign=$(git grep -nEi \
    'vineflower|fernflower|procyon|jadx|decompiled (by|from|with)|all rights reserved' \
    -- '*.rs' ':!RadTools/src/provenance.rs' || true)
[ -z "$foreign" ] || fail "foreign licence header or decompiler marker:
$foreign"

# --- 5. manifest coverage of tracked data -----------------------------------
# Scope mirrors provenance.toml: data dependencies only. Deployment eggs,
# editor tasks and RadBridge metadata are configuration, not game data.
listed=$(grep -E '^path[[:space:]]*=' provenance.toml \
    | sed -E 's/^path[[:space:]]*=[[:space:]]*"//; s/"[[:space:]]*$//')
tracked=$(git ls-files -- \
    'RadCore/data/**' \
    'RadVersions/*/data/**' \
    'RadVersions/*/tests/fixtures/**' \
    'docs/*.json' \
    'docs/legal/**/*.json')

missing=""
for file in $tracked; do
    found=0
    for path in $listed; do
        case "$path" in
            */)
                case "$file" in "$path"*) found=1 ;; esac
                ;;
            *)
                [ "$file" = "$path" ] && found=1
                ;;
        esac
        [ "$found" -eq 1 ] && break
    done
    [ "$found" -eq 1 ] || missing="$missing
  $file"
done
[ -z "$missing" ] || fail "tracked data files missing from provenance.toml:$missing"

echo "provenance: ok ($entries manifest entries; tracked data covered)"
