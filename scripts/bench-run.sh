#!/bin/sh
# Reproducible loadbot runner: caging (Linux systemd-run scope when
# available), host-load validity sampling, and a machine-readable result
# store under benchmarks/results/ (runs/<timestamp>-<scenario>.json,
# latest.json, bounded history.json). Generated files are never hand-edited;
# re-running this script is the only writer.
#
# Wraps: rad-tools bench loadbot (flags forwarded/owned here; see
# RadTools/src/bench.rs USAGE). This script owns no loadbot flags itself -
# needed upstream flags are listed in docs/BENCHMARKS.md.
#
# Exit status: 0 when an envelope was stored (even if loadbot itself exited
# non-zero or the run outcome was "failed" - scripts/bench-gate.sh decides
# publication); non-zero when nothing trustworthy could be stored (no
# binary, no python3, loadbot produced no/invalid JSON, store write failed).
#
# Usage:
#   sh scripts/bench-run.sh --target host:port [--bots N] [--duration S]
#       [--mode idle|walk] [--scenario ID] [--hardware-baseline NAME]
#       [--server-pid PID] [--measure-start] [--start-timeout-secs S]
#       [--proxy-restart-hint] [--username-prefix P] [--bin PATH]
#       [--out-dir DIR] [--cpu-quota PCT|none] [--memory-max SIZE|none]
#       [--no-cage] [--max-load-per-core FLOAT] [--history-max N] [-- EXTRA...]
# Env: RAD_TOOLS_BIN, BENCH_HARDWARE_BASELINE, BENCH_CPU_QUOTA,
# BENCH_MEMORY_MAX, BENCH_MAX_LOAD_PER_CORE, BENCH_HISTORY_MAX,
# BENCH_OUT_DIR, BENCH_LOADAVG_FILE (test/CI override for /proc/loadavg).
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)

target=
bots=100
duration=30
mode=idle
scenario=
hardware_baseline=${BENCH_HARDWARE_BASELINE:-unpinned}
server_pid=
measure_start=0
start_timeout=120
proxy_restart_hint=0
username_prefix=LB
bin_path=${RAD_TOOLS_BIN:-}
out_dir=${BENCH_OUT_DIR:-"$root/benchmarks/results"}
cpu_quota=${BENCH_CPU_QUOTA:-400%}
memory_max=${BENCH_MEMORY_MAX:-8G}
no_cage=0
max_load_per_core=${BENCH_MAX_LOAD_PER_CORE:-1.0}
history_max=${BENCH_HISTORY_MAX:-100}

fail() { echo "bench-run: ERROR: $*" >&2; exit 1; }
warn() { echo "WARNING: bench-run: $*" >&2; }

while [ $# -gt 0 ]; do
    case "$1" in
        --target) [ $# -ge 2 ] || fail "--target needs a value"; target=$2; shift 2 ;;
        --target=*) target=${1#--target=}; shift ;;
        --bots) [ $# -ge 2 ] || fail "--bots needs a value"; bots=$2; shift 2 ;;
        --bots=*) bots=${1#--bots=}; shift ;;
        --duration) [ $# -ge 2 ] || fail "--duration needs a value"; duration=$2; shift 2 ;;
        --duration=*) duration=${1#--duration=}; shift ;;
        --mode) [ $# -ge 2 ] || fail "--mode needs a value"; mode=$2; shift 2 ;;
        --mode=*) mode=${1#--mode=}; shift ;;
        --scenario) [ $# -ge 2 ] || fail "--scenario needs a value"; scenario=$2; shift 2 ;;
        --scenario=*) scenario=${1#--scenario=}; shift ;;
        --hardware-baseline) [ $# -ge 2 ] || fail "--hardware-baseline needs a value"; hardware_baseline=$2; shift 2 ;;
        --hardware-baseline=*) hardware_baseline=${1#--hardware-baseline=}; shift ;;
        --server-pid) [ $# -ge 2 ] || fail "--server-pid needs a value"; server_pid=$2; shift 2 ;;
        --server-pid=*) server_pid=${1#--server-pid=}; shift ;;
        --start-timeout-secs) [ $# -ge 2 ] || fail "--start-timeout-secs needs a value"; start_timeout=$2; shift 2 ;;
        --start-timeout-secs=*) start_timeout=${1#--start-timeout-secs=}; shift ;;
        --username-prefix) [ $# -ge 2 ] || fail "--username-prefix needs a value"; username_prefix=$2; shift 2 ;;
        --username-prefix=*) username_prefix=${1#--username-prefix=}; shift ;;
        --bin) [ $# -ge 2 ] || fail "--bin needs a value"; bin_path=$2; shift 2 ;;
        --bin=*) bin_path=${1#--bin=}; shift ;;
        --out-dir) [ $# -ge 2 ] || fail "--out-dir needs a value"; out_dir=$2; shift 2 ;;
        --out-dir=*) out_dir=${1#--out-dir=}; shift ;;
        --cpu-quota) [ $# -ge 2 ] || fail "--cpu-quota needs a value"; cpu_quota=$2; shift 2 ;;
        --cpu-quota=*) cpu_quota=${1#--cpu-quota=}; shift ;;
        --memory-max) [ $# -ge 2 ] || fail "--memory-max needs a value"; memory_max=$2; shift 2 ;;
        --memory-max=*) memory_max=${1#--memory-max=}; shift ;;
        --max-load-per-core) [ $# -ge 2 ] || fail "--max-load-per-core needs a value"; max_load_per_core=$2; shift 2 ;;
        --max-load-per-core=*) max_load_per_core=${1#--max-load-per-core=}; shift ;;
        --history-max) [ $# -ge 2 ] || fail "--history-max needs a value"; history_max=$2; shift 2 ;;
        --history-max=*) history_max=${1#--history-max=}; shift ;;
        --measure-start) measure_start=1; shift ;;
        --proxy-restart-hint) proxy_restart_hint=1; shift ;;
        --no-cage) no_cage=1; shift ;;
        --) shift; break ;;
        -h|--help)
            echo "Usage: sh scripts/bench-run.sh --target host:port [options] [-- EXTRA...]"
            echo "See the header of scripts/bench-run.sh for all options and env vars."
            exit 0 ;;
        *) fail "unknown argument: $1" ;;
    esac
done
# Remaining "$@" are extra loadbot args (forwarded verbatim; do not repeat
# flags owned above - loadbot's last-wins behaviour is not relied on).

[ -n "$target" ] || fail "--target host:port is required"
case "$mode" in idle|walk) ;; *) fail "--mode must be idle or walk, got: $mode" ;; esac
[ -n "$scenario" ] || scenario="$mode-$bots"

python_bin=
if command -v python3 >/dev/null 2>&1; then
    python_bin=python3
elif command -v python >/dev/null 2>&1; then
    python_bin=python
else
    fail "no python3/python on PATH; cannot maintain the JSON result store (install python3 or run under WSL/CI)"
fi

# --- binary discovery ---------------------------------------------------------
if [ -z "$bin_path" ]; then
    for cand in "$root/target/debug/rad-tools" "$root/target/debug/rad-tools.exe" \
                "$root/target/release/rad-tools" "$root/target/release/rad-tools.exe" rad-tools; do
        if [ -x "$cand" ] || { [ -f "$cand" ] && command -v "$cand" >/dev/null 2>&1; }; then
            bin_path=$cand
            break
        fi
        case "$cand" in
            rad-tools) command -v rad-tools >/dev/null 2>&1 && bin_path=rad-tools ;;
        esac
    done
fi
[ -n "$bin_path" ] || fail "rad-tools binary not found (build it, set RAD_TOOLS_BIN, or pass --bin)"
echo "bench-run: binary=$bin_path scenario=$scenario baseline=$hardware_baseline"

# --- host-load sampling ---------------------------------------------------------
# $1 label; sets sample_load1/sample_cores/sample_per_core/sample_source.
sample_load() {
    sample_load1=; sample_cores=; sample_per_core=; sample_source=
    load_file=
    if [ -n "${BENCH_LOADAVG_FILE:-}" ]; then
        load_file=$BENCH_LOADAVG_FILE; sample_source="BENCH_LOADAVG_FILE"
    elif [ -r /proc/loadavg ]; then
        load_file=/proc/loadavg; sample_source="/proc/loadavg"
    fi
    [ -n "$load_file" ] || return 0
    sample_load1=$(awk '{print $1}' "$load_file" 2>/dev/null || true)
    if command -v nproc >/dev/null 2>&1; then
        sample_cores=$(nproc 2>/dev/null || true)
    fi
    [ -n "$sample_cores" ] || sample_cores=$(getconf _NPROCESSORS_ONLN 2>/dev/null || true)
    [ -n "$sample_cores" ] || sample_cores=1
    case "$sample_cores" in ''|*[!0-9]*) sample_cores=1 ;; esac
    [ "$sample_cores" -ge 1 ] || sample_cores=1
    if [ -n "$sample_load1" ]; then
        sample_per_core=$(awk -v l="$sample_load1" -v c="$sample_cores" 'BEGIN { printf "%.4f", l / c }')
    fi
}
sample_load
load_before_load1=$sample_load1; load_before_cores=$sample_cores
load_before_per_core=$sample_per_core; load_source=$sample_source
echo "bench-run: host load before: load1=${load_before_load1:-n/a} cores=${load_before_cores:-n/a} per-core=${load_before_per_core:-n/a} source=${load_source:-none}"

# --- caging (Linux systemd-run scope; loud fallback everywhere else)------------
cage_method=none
cage_applied=false
cage_detail="not attempted"
os_name=$(uname -s 2>/dev/null || echo unknown)
if [ "$no_cage" = 1 ] || [ "$cpu_quota" = none ] || [ "$memory_max" = none ]; then
    cage_detail="disabled by flag/env (--no-cage or quota/memory=none)"
    warn "cgroup caging disabled by request; run is UNCAGED"
elif [ "$os_name" != Linux ]; then
    cage_detail="cgroups unavailable on $os_name (Windows/dev hosts cannot apply systemd-run scopes)"
    warn "cgroup caging unavailable on $os_name; run is UNCAGED (host-load validity will be UNKNOWN)"
elif ! command -v systemd-run >/dev/null 2>&1; then
    cage_detail="systemd-run not on PATH"
    warn "systemd-run not found; run is UNCAGED"
else
    if systemd-run --user --scope -p "CPUQuota=$cpu_quota" -p "MemoryMax=$memory_max" /bin/true >/dev/null 2>&1; then
        cage_method=systemd-run
        cage_applied=true
        cage_detail="systemd-run --user --scope -p CPUQuota=$cpu_quota -p MemoryMax=$memory_max (probe ok)"
        echo "bench-run: caging applied: $cage_detail"
    else
        cage_detail="systemd-run probe failed (no user systemd session, e.g. container/CI without systemd)"
        warn "systemd-run probe failed; run is UNCAGED (see benchmarks/README.md)"
    fi
fi

mkdir -p "$out_dir/runs" || fail "cannot create $out_dir/runs"
raw_file=$(mktemp "${TMPDIR:-/tmp}/radbench.XXXXXX" 2>/dev/null || printf '%s/runs/.raw.%s.json' "$out_dir" "$$")
trap 'rm -f "$raw_file"' EXIT INT TERM

# --- loadbot invocation ---------------------------------------------------------
run_loadbot() {
    # "$@" starts as forwarded extras; append the conditional owned flags.
    if [ -n "$server_pid" ]; then set -- "$@" --server-pid "$server_pid"; fi
    if [ "$measure_start" = 1 ]; then set -- "$@" --measure-start; fi
    if [ "$proxy_restart_hint" = 1 ]; then set -- "$@" --proxy-restart-hint; fi
    if [ "$cage_applied" = true ]; then
        systemd-run --user --scope -p "CPUQuota=$cpu_quota" -p "MemoryMax=$memory_max" \
            "$bin_path" bench loadbot --target "$target" --bots "$bots" --duration "$duration" \
            --mode "$mode" --start-timeout-secs "$start_timeout" --username-prefix "$username_prefix" \
            --out "$raw_file" "$@"
    else
        "$bin_path" bench loadbot --target "$target" --bots "$bots" --duration "$duration" \
            --mode "$mode" --start-timeout-secs "$start_timeout" --username-prefix "$username_prefix" \
            --out "$raw_file" "$@"
    fi
}

loadbot_rc=0
run_loadbot "$@" || loadbot_rc=$?
echo "bench-run: loadbot exit code: $loadbot_rc"

sample_load
load_after_load1=$sample_load1; load_after_cores=$sample_cores
load_after_per_core=$sample_per_core
echo "bench-run: host load after: load1=${load_after_load1:-n/a} cores=${load_after_cores:-n/a} per-core=${load_after_per_core:-n/a}"

[ -s "$raw_file" ] || fail "loadbot produced no JSON report (exit $loadbot_rc); nothing stored"

timestamp=$(date -u +%Y%m%dT%H%M%SZ 2>/dev/null || date +%Y%m%dT%H%M%S)
run_id="$timestamp-$scenario"
dest_file="$out_dir/runs/$run_id.json"
n=1
while [ -e "$dest_file" ]; do
    n=$((n + 1))
    run_id="$timestamp-$scenario-$n"
    dest_file="$out_dir/runs/$run_id.json"
done

git_sha=
if command -v git >/dev/null 2>&1; then
    git_sha=$(git -C "$root" rev-parse --short HEAD 2>/dev/null || true)
fi

# --- wrap + store (python3 JSON merge; atomic-ish replace) ----------------------
"$python_bin" - "$raw_file" "$dest_file" "$out_dir/latest.json" "$out_dir/history.json" \
    "$history_max" "$scenario" "$hardware_baseline" "$timestamp" "$git_sha" \
    "$loadbot_rc" "$target" "$max_load_per_core" \
    "$load_before_load1" "$load_before_cores" "$load_before_per_core" "$load_source" \
    "$load_after_load1" "$load_after_cores" "$load_after_per_core" \
    "$cage_method" "$cage_applied" "$cpu_quota" "$memory_max" "$cage_detail" <<'PYEOF' \
    || fail "failed to wrap/store loadbot JSON into $out_dir"
import json
import os
import sys

(raw, dest, latest_path, history_path, history_max, scenario, baseline,
 timestamp, git_sha, loadbot_rc, target, max_load,
 b_load, b_cores, b_per, source, a_load, a_cores, a_per,
 cage_method, cage_applied, cpu_quota, memory_max, cage_detail) = sys.argv[1:]


def num(text):
    try:
        return float(text) if text != "" else None
    except ValueError:
        return None


def host_load(load1, cores, per_core):
    if per_core == "" or load1 == "":
        return None
    return {
        "loadavg_1m": num(load1),
        "cores": int(num(cores)) if num(cores) is not None else None,
        "loadavg_1m_per_core": num(per_core),
        "source": source or None,
    }


before, after = host_load(b_load, b_cores, b_per), host_load(a_load, a_cores, a_per)
reasons = []
validity = "valid"
for label, stamp in (("before", before), ("after", after)):
    if stamp is None:
        validity = "unknown"
    elif num(max_load) is not None and stamp["loadavg_1m_per_core"] > float(max_load):
        validity = "invalid"
        reasons.append(
            f"host load {label}: {stamp['loadavg_1m_per_core']:.2f}/core "
            f"(loadavg1={stamp['loadavg_1m']}, cores={stamp['cores']}) "
            f"exceeds {max_load}/core"
        )
if validity == "unknown":
    reasons.append("no Linux loadavg sample available on this host; validity cannot be established")

with open(raw, "r", encoding="utf-8") as fh:
    envelope = json.load(fh)
if not isinstance(envelope, dict):
    print("bench-run: loadbot JSON is not an object", file=sys.stderr)
    sys.exit(1)

envelope["bench_run"] = {
    "schema": "radbyte.bench-run/v1",
    "run_id": f"{timestamp}-{scenario}",
    "timestamp_utc": timestamp,
    "scenario": scenario,
    "hardware_baseline": baseline,
    "target": target,
    "git_sha": git_sha or None,
    "loadbot_exit_code": int(loadbot_rc),
    "validity": validity,
    "validity_reasons": reasons,
    "max_load_per_core": num(max_load),
    "host_load_before": before,
    "host_load_after": after,
    "caging": {
        "method": cage_method,
        "applied": cage_applied == "true",
        "cpu_quota": cpu_quota,
        "memory_max": memory_max,
        "detail": cage_detail,
    },
}

def write_atomic(path, payload):
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(payload, fh, indent=2, sort_keys=False)
        fh.write("\n")
    os.replace(tmp, path)


write_atomic(dest, envelope)
write_atomic(latest_path, envelope)

history = []
if os.path.exists(history_path):
    with open(history_path, "r", encoding="utf-8") as fh:
        existing = json.load(fh)
    if isinstance(existing, list):
        history = [h for h in existing if isinstance(h, dict)]
    elif isinstance(existing, dict):
        history = [existing]
history.append(envelope)
keep = int(history_max) if str(history_max).isdigit() and int(history_max) > 0 else 100
history = history[-keep:]
write_atomic(history_path, history)

print(f"bench-run: stored {dest}")
print(f"bench-run: updated {latest_path} and {history_path} (history entries: {len(history)}, cap {keep})")
print(f"bench-run: validity={validity} caging_applied={cage_applied}")
PYEOF

if [ "$loadbot_rc" != 0 ]; then
    echo "bench-run: loadbot exited $loadbot_rc; envelope stored, bench-gate.sh decides publication" >&2
fi
echo "bench-run: done (gate with: sh scripts/bench-gate.sh)"
