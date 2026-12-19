#!/usr/bin/env bash
# gen-oracle-fixtures.sh — regenerate the REAL vanilla golden fixtures used by
# RadVersions/v26_3/tests/oracle_golden.rs.
#
# What it does, per seed:
#   1. Creates a throwaway server directory, accepts the EULA, and writes a
#      minimal headless server.properties (fixed level-seed, online-mode=false,
#      spawn-protection=0, small view/simulation distance, structures off so
#      the fixtures exercise terrain generation only).
#   2. Boots the bundled Mojang server jar (versions/26.3/server-26.3.jar,
#      a self-contained bundler jar: META-INF/libraries are unpacked locally,
#      no network needed) with stdin attached to a FIFO.
#   3. Waits for the "Done (" line in the server log, then drives the console:
#      forceloads chunk (0,0) in the overworld and — for seeds listed in
#      GEN_NETHER_END_SEEDS — in the nether and the end, waits for async
#      chunk generation, runs `save-all flush`, then `stop` for a clean exit.
#   4. Copies the produced Anvil region files into
#      RadVersions/v26_3/tests/fixtures/oracle_golden/seed<seed>/world/…,
#      normalising the 26.x `dimensions/minecraft/<dim>/region` layout (and
#      the classic DIM-1/DIM1 layout, if present) to the classic
#      region/ + DIM-1/region/ + DIM1/region/ layout the harness reads.
#   5. Rewrites manifest.json with the sha256 + size of every fixture file,
#      so RadVersions/v26_3/tests/oracle_golden.rs::fixture_manifest_hashes_match
#      can detect silent corruption or hand-edited fixtures.
#
# Requirements: bash, coreutils (sha256sum, mkfifo, stat), and a Java 25+
# `java` on PATH (or JAVA_BIN). No network access is required.
#
# Usage:
#   bash scripts/gen-oracle-fixtures.sh [seed ...]     # default seeds: 42 1
# Environment overrides:
#   SERVER_JAR             path to server-26.3.jar
#                          (default: <repo>/versions/26.3/server-26.3.jar)
#   JAVA_BIN               java executable (default: java)
#   OUT_DIR                fixture output dir
#                          (default: RadVersions/v26_3/tests/fixtures/oracle_golden)
#   WORK_DIR               scratch dir for server runs (default: mktemp -d)
#   SEEDS                  space-separated seeds (argv seeds win if given)
#   GEN_NETHER_END_SEEDS   seeds that also forceload nether/end (default: 42)
#   KEEP_ALL_REGIONS=1     copy every generated region file (default: keep only
#                          r.0.0.mca per dimension — bounded committed size;
#                          falls back to all files if r.0.0.mca is absent)
#   VIEW_DISTANCE          server view-distance (default: 3)
#   SIMULATION_DISTANCE    server simulation-distance (default: 3)
#   SERVER_PORT            bind port for the throwaway server (default: 25599)
#   HEAP                   -Xmx for the server JVM (default: 1536M)
#   START_TIMEOUT          seconds to wait for "Done (" (default: 900)
#   WAIT_AFTER_COMMANDS    seconds to let forceloaded chunks generate (default: 25)
#   KEEP_WORK=1            keep WORK_DIR (logs + full server dirs) for debugging
#
# Determinism note: terrain block states are a pure function of the seed, but
# region-file bytes are NOT bit-reproducible across runs (chunk timestamps,
# autosave timing, entity data). Regeneration therefore produces a fresh
# manifest.json whose hashes describe the new files; the golden test compares
# decoded block states, not raw bytes.
#
# Commit note: the repo .gitignore ignores *.mca globally, so the generated
# fixtures must be force-added:
#   git add -f RadVersions/v26_3/tests/fixtures/oracle_golden
#
# Clean-room note: fixtures are generated solely by Mojang's own server jar
# from this repository checkout. No other Minecraft server implementation was
# consulted.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SERVER_JAR="${SERVER_JAR:-$REPO_ROOT/versions/26.3/server-26.3.jar}"
JAVA_BIN="${JAVA_BIN:-java}"
OUT_DIR="${OUT_DIR:-$REPO_ROOT/RadVersions/v26_3/tests/fixtures/oracle_golden}"
VIEW_DISTANCE="${VIEW_DISTANCE:-3}"
SIMULATION_DISTANCE="${SIMULATION_DISTANCE:-3}"
SERVER_PORT="${SERVER_PORT:-25599}"
HEAP="${HEAP:-1536M}"
START_TIMEOUT="${START_TIMEOUT:-900}"
WAIT_AFTER_COMMANDS="${WAIT_AFTER_COMMANDS:-25}"
GEN_NETHER_END_SEEDS="${GEN_NETHER_END_SEEDS:-42}"
KEEP_WORK="${KEEP_WORK:-0}"

if [ "$#" -gt 0 ]; then
    SEEDS="$*"
else
    SEEDS="${SEEDS:-42 1}"
fi

WORK_DIR="${WORK_DIR:-}"
CREATED_WORK_DIR=0
if [ -z "$WORK_DIR" ]; then
    WORK_DIR="$(mktemp -d)"
    CREATED_WORK_DIR=1
fi

cleanup() {
    if [ "$CREATED_WORK_DIR" = "1" ] && [ "$KEEP_WORK" != "1" ]; then
        rm -rf "$WORK_DIR"
    fi
}
trap cleanup EXIT

die() {
    echo "gen-oracle-fixtures: ERROR: $*" >&2
    exit 1
}

command -v "$JAVA_BIN" >/dev/null 2>&1 || die "java executable not found: $JAVA_BIN (set JAVA_BIN)"
[ -f "$SERVER_JAR" ] || die "server jar not found: $SERVER_JAR (set SERVER_JAR)"
mkdir -p "$WORK_DIR" "$OUT_DIR"

# Dimension source dirs inside a generated world, newest layout first.
# Emits "<dimension-id>\t<relative-dir>" lines.
dimension_dirs() {
    # 26.3 layout: dimensions/minecraft/<dim>/region. Classic layout
    # (region/, DIM-1/region/, DIM1/region/) listed second for older jars.
    printf 'minecraft:overworld\tdimensions/minecraft/overworld/region\n'
    printf 'minecraft:overworld\tregion\n'
    printf 'minecraft:the_nether\tdimensions/minecraft/the_nether/region\n'
    printf 'minecraft:the_nether\tDIM-1/region\n'
    printf 'minecraft:the_end\tdimensions/minecraft/the_end/region\n'
    printf 'minecraft:the_end\tDIM1/region\n'
}

# Normalised destination dir (classic layout) for a dimension id.
dest_dir_for() {
    case "$1" in
        "minecraft:overworld") printf 'region' ;;
        "minecraft:the_nether") printf 'DIM-1/region' ;;
        "minecraft:the_end") printf 'DIM1/region' ;;
        *) die "unknown dimension $1" ;;
    esac
}

in_list() {
    # in_list <needle> <space-separated list>
    case " $2 " in
        *" $1 "*) return 0 ;;
        *) return 1 ;;
    esac
}

run_seed() {
    local seed="$1"
    local run_dir="$WORK_DIR/seed$seed"
    local log="$WORK_DIR/seed$seed.log"
    local fifo="$WORK_DIR/seed$seed.console"
    mkdir -p "$run_dir"
    # Always generate a fresh world: a reused WORK_DIR must never make the
    # server load a previous run's world instead of generating from the seed.
    rm -rf "$run_dir/world"

    printf 'eula=true\n' > "$run_dir/eula.txt"
    cat > "$run_dir/server.properties" <<EOF
level-name=world
gamemode=creative
difficulty=peaceful
spawn-protection=0
online-mode=false
prevent-proxy-connections=false
server-ip=127.0.0.1
server-port=$SERVER_PORT
level-seed=$seed
view-distance=$VIEW_DISTANCE
simulation-distance=$SIMULATION_DISTANCE
max-players=2
white-list=false
pvp=false
spawn-monsters=false
spawn-animals=false
generate-structures=false
enable-rcon=false
enable-query=false
enable-command-block=true
sync-chunk-writes=true
max-tick-time=600000
motd=radbyte-oracle-fixture
EOF

    rm -f "$fifo"
    if ! mkfifo "$fifo" 2>/dev/null; then
        # Some filesystems (Windows DrvFs/9p mounts under WSL) cannot hold
        # FIFOs; fall back to a native temp dir for the console pipe only.
        fifo="${TMPDIR:-/tmp}/radbyte-oracle-seed$seed-$$.console"
        rm -f "$fifo"
        mkfifo "$fifo"
    fi

    echo "gen-oracle-fixtures: seed $seed: starting vanilla server in $run_dir"
    (
        cd "$run_dir"
        exec "$JAVA_BIN" "-Xmx$HEAP" -Xms512M -jar "$SERVER_JAR" nogui < "$fifo" > "$log" 2>&1
    ) &
    local pid=$!
    # Open the FIFO for writing so the server never sees console EOF.
    exec 3>"$fifo"

    local deadline=$((SECONDS + START_TIMEOUT))
    while ! grep -q 'Done (' "$log" 2>/dev/null; do
        if ! kill -0 "$pid" 2>/dev/null; then
            exec 3>&- || true
            tail -40 "$log" >&2 || true
            die "seed $seed: server exited before Done (see $log)"
        fi
        if [ "$SECONDS" -ge "$deadline" ]; then
            exec 3>&- || true
            kill "$pid" 2>/dev/null || true
            tail -40 "$log" >&2 || true
            die "seed $seed: timed out after ${START_TIMEOUT}s waiting for Done (see $log)"
        fi
        sleep 2
    done
    echo "gen-oracle-fixtures: seed $seed: server Done, driving console commands"

    printf 'forceload add 0 0\n' >&3
    if in_list "$seed" "$GEN_NETHER_END_SEEDS"; then
        printf 'execute in minecraft:the_nether run forceload add 0 0\n' >&3
        printf 'execute in minecraft:the_end run forceload add 0 0\n' >&3
    fi
    sleep "$WAIT_AFTER_COMMANDS"
    printf 'save-all flush\n' >&3
    sleep 5
    printf 'stop\n' >&3

    local stop_deadline=$((SECONDS + 180))
    while kill -0 "$pid" 2>/dev/null; do
        if [ "$SECONDS" -ge "$stop_deadline" ]; then
            echo "gen-oracle-fixtures: seed $seed: stop did not exit in 180s, killing" >&2
            kill "$pid" 2>/dev/null || true
            break
        fi
        sleep 2
    done
    wait "$pid" 2>/dev/null || true
    exec 3>&-
    rm -f "$fifo"

    local world_dir="$run_dir/world"
    if [ ! -d "$world_dir/dimensions/minecraft/overworld/region" ] && [ ! -d "$world_dir/region" ]; then
        tail -40 "$log" >&2 || true
        die "seed $seed: no overworld region dir produced (see $log)"
    fi

    rm -rf "$OUT_DIR/seed$seed"
    local copied=0
    local dim_id rel_dir dest_abs src_file base dest_rel
    while IFS=$(printf '\t') read -r dim_id rel_dir; do
        dest_rel="$(dest_dir_for "$dim_id")"
        dest_abs="$OUT_DIR/seed$seed/world/$dest_rel"
        mkdir -p "$dest_abs"
        for src_file in "$world_dir/$rel_dir"/*.mca; do
            [ -e "$src_file" ] || continue
            base="$(basename "$src_file")"
            # First layout that produced the file wins; later duplicates
            # (classic vs dimensions/ layout) are identical-dimension copies.
            if [ ! -e "$dest_abs/$base" ]; then
                cp "$src_file" "$dest_abs/$base"
                copied=$((copied + 1))
            fi
        done
    done <<EOF2
$(dimension_dirs)
EOF2

    [ "$copied" -gt 0 ] || die "seed $seed: server ran but produced no .mca region files"

    # Bound the committed fixture size: keep only r.0.0.mca per dimension
    # (it always contains the forceloaded/spawn quadrant for our seeds).
    # If a dimension produced no r.0.0.mca, keep whatever it produced.
    if [ "${KEEP_ALL_REGIONS:-0}" != "1" ]; then
        local pruned=0
        local dim_dir
        for dim_dir in "$OUT_DIR/seed$seed/world/region" "$OUT_DIR/seed$seed/world/DIM-1/region" "$OUT_DIR/seed$seed/world/DIM1/region"; do
            if [ -f "$dim_dir/r.0.0.mca" ]; then
                for src_file in "$dim_dir"/r.*.mca; do
                    [ -e "$src_file" ] || continue
                    if [ "$src_file" != "$dim_dir/r.0.0.mca" ]; then
                        rm -f "$src_file"
                        pruned=$((pruned + 1))
                    fi
                done
            fi
        done
        echo "gen-oracle-fixtures: seed $seed: pruned $pruned non-r.0.0 region file(s) (set KEEP_ALL_REGIONS=1 to keep all)"
    fi
    echo "gen-oracle-fixtures: seed $seed: copied $copied region file(s) to $OUT_DIR/seed$seed/world"
}

for seed in $SEEDS; do
    case "$seed" in
        '' | *[!0-9-]* | -) die "invalid seed: $seed" ;;
    esac
    run_seed "$seed"
done

# ---------------------------------------------------------------- manifest
JAR_SHA256="$(sha256sum "$SERVER_JAR" | awk '{print $1}')"
JAR_BASENAME="$(basename "$SERVER_JAR")"

manifest="$OUT_DIR/manifest.json"
{
    printf '{\n'
    printf '  "format": "radbyte-oracle-golden-manifest-v1",\n'
    printf '  "source": {\n'
    printf '    "server_jar": "versions/26.3/%s",\n' "$JAR_BASENAME"
    printf '    "server_jar_sha256": "%s",\n' "$JAR_SHA256"
    printf '    "game_version": "26.3",\n'
    printf '    "data_version": 5023,\n'
    printf '    "generator": "vanilla-server-nogui (scripts/gen-oracle-fixtures.sh)"\n'
    printf '  },\n'
    printf '  "generation": {\n'
    printf '    "view_distance": %s,\n' "$VIEW_DISTANCE"
    printf '    "simulation_distance": %s,\n' "$SIMULATION_DISTANCE"
    printf '    "generate_structures": false,\n'
    printf '    "spawn_protection": 0,\n'
    printf '    "online_mode": false\n'
    printf '  },\n'
    printf '  "files": [\n'

    first=1
    # Sorted, stable file order regardless of filesystem enumeration order.
    while IFS= read -r file; do
        rel="${file#$OUT_DIR/}"
        case "$rel" in
            seed*/world/region/*) dim="minecraft:overworld" ;;
            seed*/world/DIM-1/region/*) dim="minecraft:the_nether" ;;
            seed*/world/DIM1/region/*) dim="minecraft:the_end" ;;
            *) die "fixture file in unexpected location: $rel" ;;
        esac
        seed_part="${rel%%/*}"
        seed_num="${seed_part#seed}"
        base="$(basename "$file")"
        # base is r.<rx>.<rz>.mca
        region_part="${base%.mca}"
        rx="$(printf '%s' "$region_part" | cut -d. -f2)"
        rz="$(printf '%s' "$region_part" | cut -d. -f3)"
        sha="$(sha256sum "$file" | awk '{print $1}')"
        size="$(stat -c%s "$file" 2>/dev/null || wc -c < "$file" | tr -d ' ')"
        if [ "$first" = "1" ]; then
            first=0
        else
            printf ',\n'
        fi
        printf '    {"seed": %s, "dimension": "%s", "path": "%s", "region_rx": %s, "region_rz": %s, "size_bytes": %s, "sha256": "%s"}' \
            "$seed_num" "$dim" "$rel" "$rx" "$rz" "$size" "$sha"
    done <<EOF3
$(find "$OUT_DIR" -name '*.mca' -type f | sort)
EOF3
    printf '\n  ]\n'
    printf '}\n'
} > "$manifest"

total_files="$(find "$OUT_DIR" -name '*.mca' -type f | wc -l | tr -d ' ')"
total_bytes="$(find "$OUT_DIR" -name '*.mca' -type f -exec stat -c%s {} + 2>/dev/null | awk '{s+=$1} END {print s+0}')"
echo "gen-oracle-fixtures: wrote $manifest ($total_files region files, $total_bytes bytes)"
echo "gen-oracle-fixtures: NOTE: *.mca is gitignored in this repo; commit with:"
echo "  git add -f RadVersions/v26_3/tests/fixtures/oracle_golden"
