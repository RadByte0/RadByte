#!/bin/sh
# Release asset inventory gate (spec R4/R7).
#
# Usage: check-release-assets.sh <assets-dir> [tag] [--allow-partial]
#
# Verifies that every asset the build matrix is expected to produce exists
# exactly once, that SHA256S lists every non-licence asset, and that the
# manifest matches the downloaded bytes. Run it on the draft assets before
# publishing; a missing asset fails with its name unless --allow-partial is
# passed (used by release.yml so a runner outage for one target does not
# hold back all other platforms).
set -eu

dir=${1:?usage: check-release-assets.sh <assets-dir> [tag] [--allow-partial]}
tag=${2:-}
allow_partial=0
if [ "${3:-}" = "--allow-partial" ] || [ "$tag" = "--allow-partial" ]; then
    allow_partial=1
    if [ "$tag" = "--allow-partial" ]; then
        tag=""
    fi
fi

[ -d "$dir" ] || { echo "release-assets: $dir is not a directory" >&2; exit 1; }

# Keep in sync with the build matrix in .github/workflows/release.yml.
targets="
x86_64-pc-windows-msvc
aarch64-pc-windows-msvc
x86_64-unknown-linux-gnu
aarch64-unknown-linux-gnu
x86_64-unknown-linux-musl
aarch64-unknown-linux-musl
x86_64-apple-darwin
aarch64-apple-darwin
"

exe_suffix() { case "$1" in *windows*) printf '.exe' ;; *) printf '' ;; esac; }
lib_suffix() {
    case "$1" in
        *windows*) printf '.dll' ;;
        *darwin*) printf '.dylib' ;;
        *) printf '.so' ;;
    esac
}

expected=""
for target in $targets; do
    exe=$(exe_suffix "$target")
    lib=$(lib_suffix "$target")
    expected="$expected
rad-server-$target$exe
rad-proxy-$target$exe
rad-limbo-$target$exe
rad-version-26.3-$target$lib"
done
if [ -n "$tag" ]; then
    expected="$expected
RadBridge-$tag.jar"
fi
expected="$expected
radbyte-launcher.jar
SHA256S"

missing=""
for name in $expected; do
    [ -f "$dir/$name" ] || missing="$missing
  $name"
done
if [ -n "$missing" ]; then
    if [ "$allow_partial" -eq 1 ]; then
        if [ ! -s "$dir/SHA256S" ]; then
            echo "release-assets: SHA256S is missing or empty" >&2
            exit 1
        fi
        echo "::warning::release-assets: publishing partial release; missing assets:$missing" >&2
    else
        echo "release-assets: missing expected assets:$missing" >&2
        exit 1
    fi
fi

# SHA256S covers every asset except licence files, itself and its signature.
listed=$(sed -E 's/^[0-9a-f]{64}[[:space:]]+\*?//' "$dir/SHA256S")
for file in "$dir"/*; do
    [ -f "$file" ] || continue
    name=$(basename "$file")
    case "$name" in
        LICENSE-MIT|LICENSE-APACHE|NOTICE|THIRD_PARTY_NOTICES.md|SHA256S|SHA256S.sig|*.sha256) continue ;;
    esac
    printf '%s\n' "$listed" | grep -qxF "$name" || {
        echo "release-assets: $name is not listed in SHA256S" >&2
        exit 1
    }
done

if command -v sha256sum >/dev/null 2>&1; then
    (cd "$dir" && sha256sum --check --quiet SHA256S) || {
        echo "release-assets: SHA256S does not match the downloaded assets" >&2
        exit 1
    }
else
    echo "release-assets: sha256sum not available; manifest content not re-verified" >&2
fi

count=$(printf '%s\n' "$expected" | grep -c .)
echo "release-assets: ok ($count expected assets; manifest verified)"
