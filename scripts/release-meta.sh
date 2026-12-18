#!/bin/sh
# Release metadata gate (spec R2).
#
# Runs before any release build and derives the names every later job uses:
#   * the tag (when running on a tag) must equal `v<workspace version>`;
#   * the pinned Minecraft version is read from RadCore;
#   * a missing CHANGELOG section is only a warning (spec R9).
#
# Outputs (written to $GITHUB_OUTPUT when it is set): version, tag,
# minecraft_version, bridge_jar.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

tag=""
case "${GITHUB_REF:-}" in
    refs/tags/*) tag=${GITHUB_REF#refs/tags/} ;;
esac
# Local runs may set only GITHUB_REF_NAME.
if [ -z "$tag" ] && [ -z "${GITHUB_REF:-}" ] && [ -n "${GITHUB_REF_NAME:-}" ]; then
    tag=$GITHUB_REF_NAME
fi

version=$(tr -d '\r' < Cargo.toml | awk -F'"' '/^\[workspace\.package\]/{section=1} section && /^version[[:space:]]*=/{print $2; exit}')
[ -n "$version" ] || { echo "release-meta: workspace version not found in Cargo.toml" >&2; exit 1; }

minecraft=$(tr -d '\r' < RadCore/src/lib.rs | sed -n 's/^pub const MINECRAFT_VERSION: &str = "\(.*\)";$/\1/p' | head -n 1)
[ -n "$minecraft" ] || { echo "release-meta: MINECRAFT_VERSION not found in RadCore/src/lib.rs" >&2; exit 1; }

if [ -n "$tag" ]; then
    case "$tag" in
        v*) ;;
        *) echo "release-meta: tag '$tag' does not start with 'v'" >&2; exit 1 ;;
    esac
    tag_version=${tag#v}
    if [ "$tag_version" != "$version" ]; then
        echo "release-meta: tag '$tag' does not match workspace version '$version'" >&2
        exit 1
    fi
fi

bridge_jar="RadBridge-${tag}.jar"
if [ -n "$tag" ] && ! grep -qE "^##[[:space:]]*\[${version}\]" CHANGELOG.md; then
    echo "::warning::CHANGELOG.md has no section for $version; release notes will be sparse"
fi

echo "release-meta: tag=${tag:-<none>} version=$version minecraft=$minecraft"

if [ -n "${GITHUB_OUTPUT:-}" ]; then
    {
        echo "version=$version"
        echo "tag=$tag"
        echo "minecraft_version=$minecraft"
        echo "bridge_jar=$bridge_jar"
    } >> "$GITHUB_OUTPUT"
fi
