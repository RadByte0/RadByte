#!/bin/sh
# Benchmark publication gate: evaluates a stored run (latest.json) against
# benchmarks/gate.toml and the published history (history.json).
#
# Exit status: 0 = publishable, 1 = publication blocked (reasons printed),
# 2 = usage / I/O / parse error. Pure JSON logic in python3 (CI ubuntu has
# it; TOML via tomllib, python >= 3.11, with a built-in minimal-TOML fallback
# for the restricted subset used by gate.toml). No jq dependency. When no
# python3/python is on PATH this fails loudly with exit 2 - install python3
# or run inside WSL/CI; there is deliberately no silent degraded mode.
#
# Usage:
#   sh scripts/bench-gate.sh [--gate FILE] [--latest FILE] [--history FILE]
# Env overrides: BENCH_GATE, BENCH_LATEST, BENCH_HISTORY.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)

gate_file=${BENCH_GATE:-"$root/benchmarks/gate.toml"}
latest_file=${BENCH_LATEST:-"$root/benchmarks/results/latest.json"}
history_file=${BENCH_HISTORY:-"$root/benchmarks/results/history.json"}

while [ $# -gt 0 ]; do
    case "$1" in
        --gate) [ $# -ge 2 ] || { echo "bench-gate: --gate needs a value" >&2; exit 2; }; gate_file=$2; shift 2 ;;
        --gate=*) gate_file=${1#--gate=}; shift ;;
        --latest) [ $# -ge 2 ] || { echo "bench-gate: --latest needs a value" >&2; exit 2; }; latest_file=$2; shift 2 ;;
        --latest=*) latest_file=${1#--latest=}; shift ;;
        --history) [ $# -ge 2 ] || { echo "bench-gate: --history needs a value" >&2; exit 2; }; history_file=$2; shift 2 ;;
        --history=*) history_file=${1#--history=}; shift ;;
        -h|--help)
            echo "Usage: sh scripts/bench-gate.sh [--gate FILE] [--latest FILE] [--history FILE]"
            echo "Defaults: benchmarks/gate.toml, benchmarks/results/latest.json,"
            echo "benchmarks/results/history.json (relative to the repo root)."
            exit 0 ;;
        *) echo "bench-gate: unknown argument: $1" >&2; exit 2 ;;
    esac
done

python_bin=
if command -v python3 >/dev/null 2>&1; then
    python_bin=python3
elif command -v python >/dev/null 2>&1; then
    python_bin=python
else
    echo "bench-gate: no python3/python on PATH; cannot evaluate JSON gate" >&2
    echo "bench-gate: install python3 (CI ubuntu ships it) or run under WSL" >&2
    exit 2
fi

# Family handled on the strings: python reads configs/JSON and prints report.
exec "$python_bin" - "$gate_file" "$latest_file" "$history_file" <<'PYEOF'
import json
import os
import statistics
import sys

gate_path, latest_path, history_path = sys.argv[1], sys.argv[2], sys.argv[3]


def die(msg):
    print(f"bench-gate: ERROR: {msg}", file=sys.stderr)
    sys.exit(2)


# --- minimal TOML fallback (only if tomllib unavailable / forced) -----------
# Supports exactly the gate.toml subset: comments, [section] / [a.b],
# [[array.section]], key = int|float|bool|"string"|inline-table.
def _strip_comment(line):
    out, in_str = [], False
    for ch in line:
        if ch == '"':
            in_str = not in_str
        if ch == "#" and not in_str:
            break
        out.append(ch)
    return "".join(out)


def _parse_value(text):
    text = text.strip()
    if text.startswith("{"):
        inner = text[1:-1].strip()
        table = {}
        if inner:
            # split top-level commas (no nested inline tables in gate.toml
            # except handled by recursion depth tracking here)
            parts, depth, cur, in_str = [], 0, "", False
            for ch in inner:
                if ch == '"':
                    in_str = not in_str
                elif not in_str and ch == "{":
                    depth += 1
                elif not in_str and ch == "}":
                    depth -= 1
                if ch == "," and depth == 0 and not in_str:
                    parts.append(cur)
                    cur = ""
                else:
                    cur += ch
            if cur.strip():
                parts.append(cur)
            for part in parts:
                k, _, v = part.partition("=")
                table[k.strip().strip('"')] = _parse_value(v)
        return table
    if text.startswith('"'):
        return json.loads(text)
    if text in ("true", "false"):
        return text == "true"
    try:
        return int(text)
    except ValueError:
        return float(text)


def _load_toml_simple(text):
    root, cur = {}, None
    cur = root
    for raw in text.splitlines():
        line = _strip_comment(raw).strip()
        if not line:
            continue
        if line.startswith("[[") and line.endswith("]]"):
            path = line[2:-2].strip().split(".")
            node = root
            for key in path[:-1]:
                node = node.setdefault(key, {})
            lst = node.setdefault(path[-1], [])
            lst.append({})
            cur = lst[-1]
        elif line.startswith("[") and line.endswith("]"):
            cur = root
            for key in line[1:-1].strip().split("."):
                cur = cur.setdefault(key.strip('"'), {})
        else:
            key, sep, val = line.partition("=")
            if not sep:
                die(f"cannot parse gate.toml line: {raw!r}")
            cur[key.strip().strip('"')] = _parse_value(val)
    return root


def load_gate(path):
    try:
        with open(path, "r", encoding="utf-8") as fh:
            text = fh.read()
    except OSError as exc:
        die(f"cannot read gate file {path}: {exc}")
    if os.environ.get("BENCH_GATE_FORCE_SIMPLE_TOML") != "1":
        try:
            import tomllib
            return tomllib.loads(text)
        except ModuleNotFoundError:
            pass
        except Exception as exc:  # malformed TOML must not fall back silently
            die(f"cannot parse gate file {path}: {exc}")
    return _load_toml_simple(text)


def load_json(path, required):
    if not os.path.exists(path):
        if required:
            die(f"missing {path} (run scripts/bench-run.sh first)")
        return None
    try:
        with open(path, "r", encoding="utf-8") as fh:
            return json.load(fh)
    except (OSError, json.JSONDecodeError) as exc:
        die(f"cannot parse {path}: {exc}")


# --- run accessors (envelope from bench-run.sh, or raw loadbot JSON) ----------
def bench_run(run):
    sub = run.get("bench_run") if isinstance(run, dict) else None
    return sub if isinstance(sub, dict) else {}


def scenario_of(run):
    s = bench_run(run).get("scenario") or run.get("scenario")
    if s:
        return str(s)
    mode = run.get("mode", "?")
    bots = (run.get("requested") or {}).get("bots", "?")
    return f"{mode}-{bots}"


def baseline_of(run):
    b = bench_run(run).get("hardware_baseline") or run.get("hardware_baseline")
    return str(b) if b else None


def _num(value):
    return float(value) if isinstance(value, (int, float)) and not isinstance(value, bool) else None


def metric_of(run, name):
    if name == "join_p95":
        return _num(((run.get("join") or {}).get("latency") or {}).get("p95_ms"))
    if name == "join_p50":
        return _num(((run.get("join") or {}).get("latency") or {}).get("p50_ms"))
    if name == "keepalive_gap_p95":
        # Prefer a future server-side MSPT field if present; else the
        # bot-observed keepalive-gap proxy (never call the proxy server MSPT).
        for cand in (
            ((run.get("server_mspt") or {}).get("p95_ms")),
            (run.get("metrics") or {}).get("mspt_p95_ms"),
            (((run.get("bot_observed_keepalive_gaps") or {}).get("interval") or {}).get("p95_ms")),
        ):
            v = _num(cand)
            if v is not None:
                return v
        return None
    if name == "rss_per_player":
        for cand in (
            run.get("rss_per_player_bytes"),
            (run.get("metrics") or {}).get("rss_per_player_bytes"),
        ):
            v = _num(cand)
            if v is not None:
                return v
        last = _num(((run.get("server_rss") or {}).get("last_bytes")))
        connected = _num(((run.get("bots") or {}).get("connected")))
        if last is not None and connected:
            return last / connected
        return None
    if name == "measure_start":
        ms = run.get("measure_start") or {}
        if ms.get("attempted") and ms.get("success"):
            return _num(ms.get("elapsed_ms"))
        return None
    return None


METRICS = ["join_p95", "join_p50", "keepalive_gap_p95", "rss_per_player", "measure_start"]
ALIASES = {"mspt_p95": "keepalive_gap_p95"}


def normalise_band(table):
    out = {}
    for key, val in (table or {}).items():
        v = _num(val)
        if v is None:
            continue
        out[ALIASES.get(key, key)] = v
    return out


def scenario_key_match(pattern, scenario):
    if pattern == scenario:
        return True
    return pattern.endswith("-*") and scenario.startswith(pattern[:-1])


def effective_band(gate, kind, metric, scenario):
    """kind is headline|regression|max_spread; returns pct threshold or None."""
    base = normalise_band(((gate.get("bands") or {}).get(kind) or {}))
    overrides = gate.get("scenario_overrides") or {}
    chosen = None
    for pattern, fields in overrides.items():
        if scenario_key_match(str(pattern), scenario) and isinstance(fields, dict):
            chosen = fields  # exact key wins by being later; wildcards earlier
            if str(pattern) == scenario:
                break
    if chosen:
        key = f"{kind}_{metric}_pct"
        # max_spread override keys are max_spread_<metric>_pct in gate.toml
        v = _num(chosen.get(key))
        if v is not None:
            return v
    return base.get(metric)


def noise_floor(gate, metric, scenario):
    floors = {ALIASES.get(k, k): _num(v) for k, v in (gate.get("noise_floors") or {}).items()}
    overrides = gate.get("scenario_overrides") or {}
    for pattern, fields in overrides.items():
        if scenario_key_match(str(pattern), scenario) and isinstance(fields, dict):
            v = _num(fields.get(f"noise_floor_{metric}"))
            if v is not None:
                return v
            if str(pattern) == scenario:
                break
    return floors.get(metric)


def collect_errors(run):
    errs = []
    bots = run.get("bots") or {}
    for kind, count in sorted(((bots.get("outcomes_by_kind") or {}).items())):
        if kind != "ok" and isinstance(count, (int, float)) and count > 0:
            errs.append(f"{kind} x{int(count)}")
    ms_err = ((run.get("measure_start") or {}).get("error"))
    if ms_err:
        errs.append(f"measure_start: {ms_err}")
    for err in bench_run(run).get("errors") or []:
        errs.append(str(err))
    if bots.get("connected") == 0 and bots.get("attempted"):
        errs.append("zero bots connected")
    return errs


def run_key(run):
    br = bench_run(run)
    return (
        scenario_of(run),
        str(br.get("run_id") or br.get("timestamp") or run.get("unix_time_secs") or ""),
    )


def main():
    gate = load_gate(gate_path)
    latest = load_json(latest_path, required=True)
    if not isinstance(latest, dict):
        die(f"{latest_path} is not a JSON object")
    history_raw = load_json(history_path, required=False)
    if history_raw is None:
        history = []
    elif isinstance(history_raw, list):
        history = [h for h in history_raw if isinstance(h, dict)]
    elif isinstance(history_raw, dict) and isinstance(history_raw.get("runs"), list):
        history = [h for h in history_raw["runs"] if isinstance(h, dict)]
    elif isinstance(history_raw, dict):
        history = [history_raw]
    else:
        die(f"{history_path}: expected a JSON array of runs")

    # Priors: history minus the latest run itself (bench-run.sh appends the
    # current run to history before the gate runs; accept either shape).
    latest_key = run_key(latest)
    latest_dump = json.dumps(latest, sort_keys=True)
    priors_all = [
        h for h in history
        if run_key(h) != latest_key and json.dumps(h, sort_keys=True) != latest_dump
    ]

    scenario = scenario_of(latest)
    baseline = baseline_of(latest)
    validity = str(bench_run(latest).get("validity") or "unknown").lower()
    blocks, notes, warns = [], [], []

    print(f"bench-gate: scenario={scenario} baseline={baseline or 'unknown'} validity={validity}")
    print(f"bench-gate: latest={latest_path} history={history_path} priors={len(priors_all)}")

    # Validity (runner-stamped, re-derived from host-load stamps if present).
    vcfg = gate.get("validity") or {}
    max_load = _num(vcfg.get("max_load_per_core"))
    for side in ("host_load_before", "host_load_after"):
        stamp = bench_run(latest).get(side) or {}
        per_core = _num(stamp.get("loadavg_1m_per_core"))
        if per_core is not None and max_load is not None and per_core > max_load:
            blocks.append(f"host load ({side}) {per_core:.2f}/core exceeds {max_load}/core")
            validity = "invalid"
    if validity == "invalid" and vcfg.get("require_valid", True):
        reasons = bench_run(latest).get("validity_reasons") or []
        detail = "; ".join(str(r) for r in reasons) or "run stamped INVALID"
        blocks.append(f"validity: INVALID ({detail})")
    elif validity == "unknown":
        warns.append("validity UNKNOWN (no Linux loadavg sample; e.g. Windows dev host)")

    # Hardware baseline.
    hcfg = gate.get("hardware") or {}
    if hcfg.get("require_same_baseline", True) and baseline:
        mismatched = sorted({baseline_of(p) for p in priors_all if baseline_of(p) and baseline_of(p) != baseline})
        if mismatched:
            blocks.append(f"hardware baseline mismatch: latest={baseline} priors={','.join(mismatched)}")

    # Errors vs allowlist.
    allowed = ((gate.get("allowed_errors") or {}).get("entry") or [])
    if isinstance(allowed, dict):
        allowed = [allowed]
    for err in collect_errors(latest):
        hit = None
        for entry in allowed:
            if not isinstance(entry, dict):
                continue
            pat = str(entry.get("pattern") or "")
            esc = entry.get("scenario")
            if pat and pat.lower() in err.lower() and (not esc or scenario_key_match(str(esc), scenario)):
                hit = entry
                break
        if hit is not None:
            notes.append(f"allowed error tolerated: {err} (reason: {hit.get('reason', '?')}; revisit: {hit.get('revisit', '?')})")
        else:
            blocks.append(f"un-allowlisted error: {err}")

    # Comparable priors: same scenario, not INVALID. Baseline filtering is a
    # block above, not a silent filter, when require_same_baseline is on.
    priors = [p for p in priors_all
              if scenario_of(p) == scenario
              and str(bench_run(p).get("validity") or "unknown").lower() != "invalid"]
    if not priors:
        notes.append("no prior published runs for this scenario; headline/regression bands skipped (first run)")
    if baseline is None and priors:
        warns.append("latest run has no hardware_baseline stamp; baseline comparison skipped")

    def check_band(kind, metric, current, reference, ref_label):
        if current is None or reference is None:
            notes.append(f"{kind} {metric}: skipped (metric n/a)")
            return
        pct = effective_band(gate, kind, metric, scenario)
        if pct is None:
            notes.append(f"{kind} {metric}: no threshold configured; skipped")
            return
        floor = noise_floor(gate, metric, scenario) or 0.0
        delta = current - reference
        rel = (delta / reference * 100.0) if reference else 0.0
        if rel > pct and delta > floor:
            blocks.append(
                f"{kind} {metric}: {current:.4g} vs {ref_label} {reference:.4g} "
                f"(+{rel:.1f}% > {pct}% band and delta {delta:.4g} > noise floor {floor:.4g})"
            )
        else:
            notes.append(f"{kind} {metric}: {current:.4g} vs {ref_label} {reference:.4g} (+{rel:.1f}%, band {pct}%) ok")

    last_prior = priors[-1] if priors else None
    last3 = priors[-3:] if priors else []
    for metric in METRICS:
        current = metric_of(latest, metric)
        if last_prior is not None:
            check_band("headline", metric, current, metric_of(last_prior, metric), "last-published")
        if last3:
            vals = [metric_of(p, metric) for p in last3]
            vals = [v for v in vals if v is not None]
            if vals:
                check_band("regression", metric, current, statistics.median(vals),
                           f"median-of-last-{len(vals)}")

    # Spread: explicit bench_run.replicates if present, else the last up-to-3
    # priors of this scenario (current run excluded - headline/regression
    # already judge it; spread judges baseline repeatability. See gate.toml).
    spread_values = {m: [] for m in METRICS}
    reps = bench_run(latest).get("replicates")
    if isinstance(reps, list) and reps:
        for rep in reps:
            if isinstance(rep, dict) and ("join" in rep or "bots" in rep or "bench_run" in rep):
                for m in METRICS:
                    v = metric_of(rep, m)
                    if v is not None:
                        spread_values[m].append(v)
            elif isinstance(rep, dict):
                for m in METRICS:
                    v = _num(rep.get(m))
                    if v is not None:
                        spread_values[m].append(v)
    else:
        window = priors[-3:]
        for m in METRICS:
            spread_values[m] = [v for v in (metric_of(r, m) for r in window) if v is not None]

    min_spread = int(((gate.get("replicates") or {}).get("min_samples_for_spread") or 2))
    for metric in METRICS:
        vals = spread_values[metric]
        if len(vals) < min_spread:
            notes.append(f"spread {metric}: skipped (n={len(vals)} < {min_spread})")
            continue
        pct = effective_band(gate, "max_spread", metric, scenario)
        if pct is None:
            continue
        med = statistics.median(vals)
        spread = ((max(vals) - min(vals)) / med * 100.0) if med else 0.0
        if spread > pct:
            blocks.append(f"spread {metric}: {spread:.1f}% across n={len(vals)} replicates exceeds {pct}% cap")
        else:
            notes.append(f"spread {metric}: {spread:.1f}% (n={len(vals)}) within {pct}% cap")

    # Optional absolute ceilings (R-M1/R-M2; disabled in gate.toml today).
    ceilings = gate.get("ceilings") or {}
    if ceilings.get("enabled"):
        rss = _num(((latest.get("server_rss") or {}).get("last_bytes")))
        cap_rss = _num(ceilings.get("server_rss_bytes"))
        if rss is not None and cap_rss is not None and rss > cap_rss:
            blocks.append(f"ceiling: server RSS {rss:.0f} bytes exceeds {cap_rss:.0f}")
        ms = metric_of(latest, "measure_start")
        cap_ms = _num(ceilings.get("measure_start_ms"))
        if ms is not None and cap_ms is not None and ms > cap_ms:
            blocks.append(f"ceiling: measure_start {ms:.4g} ms exceeds {cap_ms:.4g} ms")

    for line in warns:
        print(f"[warn] {line}")
    for line in notes:
        print(f"[ ok ] {line}")
    if blocks:
        print("bench-gate: BLOCKED - publication would be refused:")
        for line in blocks:
            print(f"  - {line}")
        return 1
    print("bench-gate: PASS - run is within all configured bands")
    return 0


sys.exit(main())
PYEOF
