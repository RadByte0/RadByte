#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

VERSION="${1:-${VERSION:-}}"
if [ -z "$VERSION" ]; then
  RAW_VER="$(grep -m1 '^version = ' "$ROOT_DIR/Cargo.toml" | sed -E 's/version = "(.*)"/\1/')"
  VERSION="v${RAW_VER}"
fi
CLEAN_VER="${VERSION#v}"

BUILD_DIR="$SCRIPT_DIR/target/classes"
OUT_JAR="$SCRIPT_DIR/target/RadBridge-${VERSION}.jar"

rm -rf "$BUILD_DIR"
mkdir -p "$BUILD_DIR"

javac --release 8 -d "$BUILD_DIR" \
  "$SCRIPT_DIR"/src/main/java/dev/radbyte/bridge/*.java

cp -R "$SCRIPT_DIR"/src/main/resources/* "$BUILD_DIR/"
for meta in "$BUILD_DIR/plugin.yml" "$BUILD_DIR/fabric.mod.json" "$BUILD_DIR/META-INF/mods.toml" "$BUILD_DIR/META-INF/neoforge.mods.toml"; do
  sed -i.bak "s/\${VERSION}/$CLEAN_VER/g" "$meta" && rm -f "${meta}.bak"
done

jar cf "$OUT_JAR" -C "$BUILD_DIR" .
echo "Built $OUT_JAR"
