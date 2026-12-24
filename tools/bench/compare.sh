#!/usr/bin/env bash
# compare two reports from tools/bench/run.sh or tools/bench/npm.py
# usage: ./tools/bench/compare.sh <baseline.json> <candidate.json> [--threshold <pct>] [--fail-on-regression]

set -euo pipefail

if [[ $# -lt 2 ]]; then
  printf 'Usage: %s <baseline.json> <candidate.json> [--threshold <pct>] [--fail-on-regression]\n' "$0" >&2
  exit 2
fi

BASELINE="$1"
CANDIDATE="$2"
shift 2

THRESHOLD="5.0"
FAIL_ON_REGRESSION=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --threshold)
      THRESHOLD="$2"
      shift 2
      ;;
    --fail-on-regression)
      FAIL_ON_REGRESSION=1
      shift
      ;;
    *)
      printf 'Unknown argument: %s\n' "$1" >&2
      exit 2
      ;;
  esac
done

python3 - "$BASELINE" "$CANDIDATE" "$THRESHOLD" "$FAIL_ON_REGRESSION" <<'PYEOF'
import json
import sys

baseline_path = sys.argv[1]
candidate_path = sys.argv[2]
threshold = float(sys.argv[3])
fail_on_regression = sys.argv[4] == "1"

with open(baseline_path) as f:
    base = json.load(f)
with open(candidate_path) as f:
    cand = json.load(f)

HIGHER_IS_BETTER_SUFFIXES = (
    "_ops_s",
    "_per_sec",
    "_rps",
    "_qps",
    "_mb_s",
    "_gb_s",
    "_throughput",
    "_hit_rate",
    "_score",
)
HIGHER_IS_BETTER_NAMES = {"ops_per_sec", "throughput", "rps", "qps", "hit_rate", "score"}


def is_higher_better(metric):
    return metric in HIGHER_IS_BETTER_NAMES or metric.endswith(HIGHER_IS_BETTER_SUFFIXES)


def host_loaded(report):
    host = report.get("host") or {}
    cores = host.get("cores")
    if not cores:
        return False, None
    l_start = host.get("load1_start", 0.0) or 0.0
    l_end = host.get("load1_end", 0.0) or 0.0
    peak = max(l_start, l_end)
    return peak > cores, (cores, l_start, l_end)


def fmt_meta(label, report, path):
    commit = report.get("commit", "?")
    branch = report.get("branch")
    dirty = report.get("dirty")
    variant = report.get("variant")
    ts = report.get("timestamp", "?")
    parts = [commit]
    if branch:
        parts.append(branch)
    if dirty:
        parts.append("dirty")
    if variant:
        parts.append(f"variant={variant}")
    host = report.get("host") or {}
    if "cores" in host:
        parts.append(
            f"load1={host.get('load1_start', '?')}->{host.get('load1_end', '?')}/{host['cores']}c"
        )
    print(f"{label:<10} {' '.join(parts)} ({ts}) — {path}")


fmt_meta("Baseline:", base, baseline_path)
fmt_meta("Candidate:", cand, candidate_path)

if base.get("workload") != cand.get("workload"):
    sys.exit(
        f"different workloads: {base.get('workload')} and {cand.get('workload')}"
    )

base_loaded, base_host = host_loaded(base)
cand_loaded, cand_host = host_loaded(cand)
loaded_mode = base_loaded or cand_loaded

if loaded_mode:
    print()
    print(
        "WARNING: Host load exceeded CPU core count during at least one run "
        "(auto-comparing wall-time on min_ms instead of p50_ms):"
    )
    if base_loaded and base_host:
        print(
            f"  - baseline:  load1 {base_host[1]} -> {base_host[2]} on {base_host[0]} cores"
        )
    if cand_loaded and cand_host:
        print(
            f"  - candidate: load1 {cand_host[1]} -> {cand_host[2]} on {cand_host[0]} cores"
        )

print()

base_scenarios = base.get("scenarios", {})
cand_scenarios = cand.get("scenarios", {})
all_scenarios = sorted(set(base_scenarios.keys()) | set(cand_scenarios.keys()))


def normalize_metrics(metrics):
    out = dict(metrics)
    if "p50_ms" not in out and "median_ms" in out:
        out["p50_ms"] = out["median_ms"]
    return out


primary_time = "min_ms" if loaded_mode else "p50_ms"
KEY_METRICS = (primary_time, "p95_ms", "cpu_user_ms", "max_rss_kb", "size_bytes", "registry_requests")

header = f"{'Scenario':<30} {'Metric':<14} {'Baseline':>12} {'Candidate':>12} {'Delta':>11} {'Status'}"
print(header)
print("-" * len(header))

regressions = 0
improvements = 0

for name in all_scenarios:
    b_metrics = normalize_metrics(base_scenarios.get(name, {}))
    c_metrics = normalize_metrics(cand_scenarios.get(name, {}))
    metrics = [m for m in KEY_METRICS if m in b_metrics or m in c_metrics]
    if not metrics:
        metrics = sorted(set(b_metrics.keys()) | set(c_metrics.keys()))

    for m in metrics:
        bv = b_metrics.get(m)
        cv = c_metrics.get(m)
        if bv is None or cv is None:
            print(f"{name:<30} {m:<14} {str(bv):>12} {str(cv):>12} {'N/A':>11} missing")
            continue

        if bv == 0:
            pct = 0.0 if cv == 0 else 100.0
        else:
            pct = ((cv - bv) / bv) * 100.0

        higher_better = is_higher_better(m)
        if higher_better:
            is_reg = pct < -threshold
            is_imp = pct > threshold
        else:
            is_reg = pct > threshold
            is_imp = pct < -threshold

        # under host load only min_ms and load-independent metrics can gate a regression
        noisy_under_load = loaded_mode and m in ("p50_ms", "p95_ms", "mean_ms", "max_ms")

        status = "same"
        if noisy_under_load and (is_reg or is_imp):
            status = "noisy"
        elif is_reg:
            status = "REGRESSION"
            regressions += 1
        elif is_imp:
            status = "FASTER"
            improvements += 1

        print(
            f"{name:<30} {m:<14} {bv:>12.3f} {cv:>12.3f} {pct:>+10.2f}% {status}"
        )

print()
mode_note = "loaded-host min_ms mode" if loaded_mode else "quiet-host p50_ms mode"
print(
    f"Summary: {improvements} improvement(s), {regressions} regression(s) "
    f"(threshold: +/-{threshold:.1f}%, {mode_note})"
)

if fail_on_regression and regressions > 0:
    sys.exit(1)
PYEOF
