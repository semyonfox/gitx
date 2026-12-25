#!/usr/bin/env bash
# dev-only benchmark harness for nodget
# usage: ./tools/bench/run.sh [--output <path>] [--tag <name>] [--iterations <n>] [--warmup <n>] [--skip-build]
# writes json with commit, branch, dirty, variant, timestamp, host load and per-scenario metrics

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
NODGET_BIN="${NODGET_BIN:-$ROOT_DIR/target/release/nodget}"
OUTPUT_PATH=""
VARIANT="${BENCH_TAG:-default}"
ITERATIONS="${BENCH_ITERATIONS:-7}"
WARMUP="${BENCH_WARMUP:-1}"
SKIP_BUILD=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    -o|--output)
      OUTPUT_PATH="$2"
      shift 2
      ;;
    -t|--tag|--variant)
      VARIANT="$2"
      shift 2
      ;;
    -i|--iterations)
      ITERATIONS="$2"
      shift 2
      ;;
    -w|--warmup)
      WARMUP="$2"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    -h|--help)
      sed -n '2,4p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      printf 'Unknown argument: %s\n' "$1" >&2
      exit 2
      ;;
  esac
done

if [[ "$SKIP_BUILD" != "1" || ! -x "$NODGET_BIN" ]]; then
  printf 'Building release nodget binary...\n' >&2
  (cd "$ROOT_DIR" && cargo build --release --locked >&2)
fi

if [[ ! -x "$NODGET_BIN" ]]; then
  printf 'nodget binary not found or not executable: %s\n' "$NODGET_BIN" >&2
  exit 1
fi

python3 - "$ROOT_DIR" "$NODGET_BIN" "$ITERATIONS" "$WARMUP" "$OUTPUT_PATH" "$VARIANT" <<'PYEOF'
import datetime
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

root_dir = sys.argv[1]
nodget_bin = sys.argv[2]
iterations = int(sys.argv[3])
warmup = int(sys.argv[4])
output_path = sys.argv[5]
variant = sys.argv[6]


def git_info():
    commit = "unknown"
    branch = "unknown"
    dirty = False
    try:
        commit = subprocess.check_output(
            ["git", "-C", root_dir, "rev-parse", "--short", "HEAD"],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
    except Exception:
        pass
    try:
        branch = subprocess.check_output(
            ["git", "-C", root_dir, "rev-parse", "--abbrev-ref", "HEAD"],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
    except Exception:
        pass
    try:
        status = subprocess.check_output(
            ["git", "-C", root_dir, "status", "--porcelain"],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
        dirty = bool(status)
    except Exception:
        pass
    return commit, branch, dirty


def host_load1():
    try:
        return round(os.getloadavg()[0], 2)
    except (AttributeError, OSError):
        return 0.0


def runtime_info():
    try:
        return subprocess.check_output(
            ["rustc", "--version"],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
    except Exception:
        return "unknown"


def run_measured(cmd, env=None, cwd=None):
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)

    t0 = time.perf_counter_ns()
    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        env=merged_env,
        cwd=cwd,
    )
    _, status, rusage = os.wait4(proc.pid, 0)
    t1 = time.perf_counter_ns()

    stderr_bytes = proc.stderr.read() if proc.stderr else b""
    if proc.stderr:
        proc.stderr.close()

    exit_code = os.waitstatus_to_exitcode(status)
    if exit_code != 0:
        raise RuntimeError(
            f"Command failed (exit {exit_code}): {' '.join(cmd)}\n"
            f"stderr: {stderr_bytes.decode('utf-8', errors='replace')}"
        )

    wall_ms = (t1 - t0) / 1_000_000.0
    user_ms = rusage.ru_utime * 1000.0
    sys_ms = rusage.ru_stime * 1000.0
    max_rss_kb = rusage.ru_maxrss / 1024.0 if sys.platform == "darwin" else float(rusage.ru_maxrss)
    return wall_ms, user_ms, sys_ms, max_rss_kb


def percentile(sorted_vals, pct):
    if not sorted_vals:
        return 0.0
    k = (len(sorted_vals) - 1) * (pct / 100.0)
    f = int(k)
    c = min(f + 1, len(sorted_vals) - 1)
    if f == c:
        return sorted_vals[f]
    return sorted_vals[f] + (sorted_vals[c] - sorted_vals[f]) * (k - f)


def bench_scenario(name, fn, iters=None, warm=None):
    n_iters = iters if iters is not None else iterations
    n_warm = warm if warm is not None else warmup

    for _ in range(n_warm):
        fn()

    walls, users, syss, rsss = [], [], [], []
    for _ in range(n_iters):
        w, u, s, r = fn()
        walls.append(w)
        users.append(u)
        syss.append(s)
        rsss.append(r)

    walls_sorted = sorted(walls)
    result = {
        "min_ms": round(walls_sorted[0], 3),
        "p50_ms": round(percentile(walls_sorted, 50), 3),
        "p95_ms": round(percentile(walls_sorted, 95), 3),
        "max_ms": round(walls_sorted[-1], 3),
        "mean_ms": round(statistics.mean(walls), 3),
        "n": n_iters,
        "cpu_user_ms": round(statistics.median(users), 3),
        "cpu_sys_ms": round(statistics.median(syss), 3),
        "max_rss_kb": round(max(rsss), 1),
    }
    sys.stderr.write(
        f"  {name:<30s} min={result['min_ms']:7.2f}ms  p50={result['p50_ms']:7.2f}ms  "
        f"p95={result['p95_ms']:7.2f}ms  cpu={result['cpu_user_ms'] + result['cpu_sys_ms']:6.2f}ms  "
        f"rss={result['max_rss_kb']:7.0f}KB\n"
    )
    return result


def create_git_repo(repo_dir, num_extra_files=0):
    os.makedirs(repo_dir, exist_ok=True)
    with open(os.path.join(repo_dir, "nodget.toml"), "w") as f:
        f.write(
            'schema = 1\n'
            'name = "bench-tool"\n'
            'runtime = "node"\n'
            'entry = "index.js"\n'
        )
    with open(os.path.join(repo_dir, "index.js"), "w") as f:
        f.write('console.log("bench-ok");\n')

    if num_extra_files > 0:
        src_dir = os.path.join(repo_dir, "src")
        os.makedirs(src_dir, exist_ok=True)
        for i in range(num_extra_files):
            with open(os.path.join(src_dir, f"mod_{i:03d}.js"), "w") as f:
                f.write(
                    f"// Synthetic module {i}\n"
                    f"export function helper_{i}(x) {{ return x + {i}; }}\n"
                )

    git_env = os.environ.copy()
    git_env.update({
        "GIT_AUTHOR_NAME": "bench",
        "GIT_AUTHOR_EMAIL": "bench@example.com",
        "GIT_COMMITTER_NAME": "bench",
        "GIT_COMMITTER_EMAIL": "bench@example.com",
    })
    subprocess.check_call(
        ["git", "init", "-q", "-b", "main"], cwd=repo_dir, env=git_env
    )
    subprocess.check_call(["git", "add", "."], cwd=repo_dir, env=git_env)
    subprocess.check_call(
        ["git", "commit", "-q", "-m", "initial"], cwd=repo_dir, env=git_env
    )
    subprocess.check_call(["git", "tag", "v1.0.0"], cwd=repo_dir, env=git_env)


load1_start = host_load1()
tmp_root = tempfile.mkdtemp(prefix="nodget-bench-")
try:
    base_cache = os.path.join(tmp_root, "cache")
    base_bin = os.path.join(tmp_root, "bin")
    base_home = os.path.join(tmp_root, "home")
    os.makedirs(base_cache, exist_ok=True)
    os.makedirs(base_bin, exist_ok=True)
    os.makedirs(base_home, exist_ok=True)

    rules = os.path.join(tmp_root, "rules.toml")
    with open(rules, "w") as file:
        file.write("yes_flag = true\n")
    base_env = {
        "NODGET_RULES": rules,
        "NODGET_CACHE_DIR": base_cache,
        "NODGET_BIN_DIR": base_bin,
        "HOME": base_home,
        "XDG_CONFIG_HOME": os.path.join(base_home, ".config"),
        "XDG_CACHE_HOME": os.path.join(base_home, ".cache"),
        "XDG_DATA_HOME": os.path.join(base_home, ".local", "share"),
    }

    minimal_fixture = os.path.join(root_dir, "fixtures", "minimal-tool")
    node_fixture = os.path.join(root_dir, "fixtures", "valid-node-tool")

    small_repo = os.path.join(tmp_root, "small-repo")
    create_git_repo(small_repo, num_extra_files=0)
    small_repo_url = f"file://{small_repo}"

    large_repo = os.path.join(tmp_root, "large-repo")
    create_git_repo(large_repo, num_extra_files=150)

    scenarios = {}
    sys.stderr.write(f"Running nodget benchmark suite (variant={variant}, load1={load1_start})...\n")

    bin_size = os.path.getsize(nodget_bin)
    scenarios["binary_artifact"] = {
        "size_bytes": bin_size,
        "size_mb": round(bin_size / (1024 * 1024), 3),
    }

    scenarios["cli_version"] = bench_scenario(
        "cli_version",
        lambda: run_measured([nodget_bin, "--version"], env=base_env),
    )
    scenarios["cli_help"] = bench_scenario(
        "cli_help",
        lambda: run_measured([nodget_bin, "--help"], env=base_env),
    )
    scenarios["cli_completion_bash"] = bench_scenario(
        "cli_completion_bash",
        lambda: run_measured([nodget_bin, "completion", "bash"], env=base_env),
    )

    scenarios["inspect_local_minimal_json"] = bench_scenario(
        "inspect_local_minimal_json",
        lambda: run_measured(
            [nodget_bin, "inspect", minimal_fixture, "--format", "json"],
            env=base_env,
        ),
    )
    scenarios["inspect_local_node_json"] = bench_scenario(
        "inspect_local_node_json",
        lambda: run_measured(
            [nodget_bin, "inspect", node_fixture, "--format", "json"],
            env=base_env,
        ),
    )
    scenarios["inspect_large_repo_150_files"] = bench_scenario(
        "inspect_large_repo_150_files",
        lambda: run_measured(
            [nodget_bin, "inspect", large_repo, "--format", "json"],
            env=base_env,
        ),
    )

    cold_counter = [0]

    def git_inspect_cold():
        cold_counter[0] += 1
        cdir = os.path.join(tmp_root, f"cold-cache-{cold_counter[0]}")
        env = dict(base_env, NODGET_CACHE_DIR=cdir)
        return run_measured(
            [nodget_bin, "inspect", small_repo_url, "--format", "json"],
            env=env,
        )

    scenarios["git_inspect_cold"] = bench_scenario(
        "git_inspect_cold",
        git_inspect_cold,
        iters=max(3, min(iterations, 5)),
        warm=1,
    )

    run_measured(
        [nodget_bin, "inspect", small_repo_url, "--format", "json"],
        env=base_env,
    )
    scenarios["git_inspect_warm"] = bench_scenario(
        "git_inspect_warm",
        lambda: run_measured(
            [nodget_bin, "inspect", small_repo_url, "--format", "json"],
            env=base_env,
        ),
    )

    scenarios["run_local_preview"] = bench_scenario(
        "run_local_preview",
        lambda: run_measured(
            [nodget_bin, "run", minimal_fixture, "--preview"],
            env=base_env,
        ),
    )
    scenarios["run_local_exec"] = bench_scenario(
        "run_local_exec",
        lambda: run_measured(
            [nodget_bin, "run", minimal_fixture, "--yes"],
            env=base_env,
        ),
    )
    scenarios["run_git_warm_exec"] = bench_scenario(
        "run_git_warm_exec",
        lambda: run_measured(
            [nodget_bin, "run", small_repo_url, "--yes"],
            env=base_env,
        ),
    )

    scenarios["search_offline_cache"] = bench_scenario(
        "search_offline_cache",
        lambda: run_measured(
            [
                nodget_bin,
                "search",
                "bench",
                "--offline",
                "--source",
                "cache",
                "--format",
                "json",
            ],
            env=base_env,
        ),
    )
    scenarios["cache_list"] = bench_scenario(
        "cache_list",
        lambda: run_measured([nodget_bin, "cache", "list"], env=base_env),
    )
    scenarios["list_shims"] = bench_scenario(
        "list_shims",
        lambda: run_measured([nodget_bin, "list"], env=base_env),
    )
    scenarios["doctor"] = bench_scenario(
        "doctor",
        lambda: run_measured([nodget_bin, "doctor"], env=base_env),
    )

    load1_end = host_load1()
    commit, branch, dirty = git_info()

    report = {
        "commit": commit,
        "branch": branch,
        "dirty": dirty,
        "variant": variant,
        "timestamp": datetime.datetime.now(datetime.timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        ),
        "host": {
            "cores": os.cpu_count() or 1,
            "load1_start": load1_start,
            "load1_end": load1_end,
            "kernel": f"{platform.system()} {platform.release()}",
            "runtime": runtime_info(),
        },
        "scenarios": scenarios,
    }

    rendered = json.dumps(report, indent=2) + "\n"
    if output_path:
        os.makedirs(os.path.dirname(os.path.abspath(output_path)), exist_ok=True)
        with open(output_path, "w") as f:
            f.write(rendered)
        sys.stderr.write(f"Wrote benchmark results to {output_path}\n")
    else:
        sys.stdout.write(rendered)
finally:
    shutil.rmtree(tmp_root, ignore_errors=True)
PYEOF
