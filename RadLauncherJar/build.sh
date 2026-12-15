#!/bin/sh
# Build dist/radbyte-launcher.jar (starter jar, < 50 KiB, no native binary).
# Requires a JDK (javac + jar). No Maven/Gradle, no network, no dependencies.
# Usage: ./build.sh            (version from $RADBYTE_VERSION, default 0.17.3)
#        RADBYTE_VERSION=0.18.0 ./build.sh
set -eu

cd "$(dirname "$0")"
VERSION="${RADBYTE_VERSION:-0.17.3}"
# Manifest values must not contain a leading v mismatch: normalize to x.y.z.
VERSION="${VERSION#v}"
VERSION="${VERSION#V}"

command -v javac >/dev/null 2>&1 || { echo "error: javac not found; install a JDK (17+ recommended)" >&2; exit 1; }
command -v jar >/dev/null 2>&1 || { echo "error: jar not found; install a JDK" >&2; exit 1; }

rm -rf build dist
mkdir -p build/classes dist

# Java 8 source/target where the JDK still accepts it (Ed25519 sig check is
# feature-detected at runtime and needs Java 15+ only when a pubkey is set).
javac -source 8 -target 8 -encoding UTF-8 -nowarn \
    -d build/classes \
    src/main/java/io/radbyte/launcher/Main.java

cp src/main/resources/launcher.properties build/classes/launcher.properties

cat > build/MANIFEST.MF <<EOF
Manifest-Version: 1.0
Main-Class: io.radbyte.launcher.Main
Radbyte-Version: $VERSION
Created-By: RadByte RadLauncherJar build.sh
EOF

jar cfm dist/radbyte-launcher.jar build/MANIFEST.MF -C build/classes .

SIZE=$(wc -c < dist/radbyte-launcher.jar | tr -d ' ')
echo "built dist/radbyte-launcher.jar ($SIZE bytes)"
if [ "$SIZE" -ge 51200 ]; then
    echo "error: jar is $SIZE bytes, over the 50 KiB budget" >&2
    exit 1
fi

# Smoke test: --radbyte-help must print usage without any network access.
java -jar dist/radbyte-launcher.jar --radbyte-help >/dev/null
echo "smoke test OK: java -jar dist/radbyte-launcher.jar --radbyte-help"
