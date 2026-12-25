#!/usr/bin/env python3
"""dev-only comparison of one-off package runners on a synthetic loopback registry

usage: ./tools/bench/npm.py [--nodget PATH] [--iterations N] [--output PATH]
                          [--only checks|timings]

every home, cache and package lives in a temporary directory, and nothing
reaches the public registry. timings use the report shape of run.sh, so
compare.sh reads them. a sample only counts when the runner printed exactly
what the requested version prints
"""

import argparse
import base64
import datetime
import hashlib
import io
import json
import os
import pathlib
import platform
import pty
import shutil
import statistics
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# change this when the packages or commands change, reports with different
# workloads are not comparable
WORKLOAD = "npm-1"
ROOT = pathlib.Path(__file__).resolve().parents[2]
RUNNERS = ("nodget-npm", "nodget-pnpm", "npm", "pnpm", "bun")


def cli(text):
    return f"#!/usr/bin/env node\nconsole.log([{text}, ...process.argv.slice(2)].join(' '))\n"


def tarball(manifest, files):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as archive:
        for name, body in {"package.json": json.dumps(manifest), **files}.items():
            entry = tarfile.TarInfo(f"package/{name}")
            entry.size = len(body.encode())
            entry.mode = 0o644 if name.endswith(".json") else 0o755
            archive.addfile(entry, io.BytesIO(body.encode()))
    return out.getvalue()


class Registry:
    def __init__(self):
        self.packages, self.tags, self.files, self.requests = {}, {}, {}, []
        registry = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):
                path = self.path.split("?")[0].replace("%2f", "/").strip("/")
                registry.requests.append(path)
                body = registry.answer(path)
                self.send_response(200 if body else 404)
                self.send_header("Content-Length", str(len(body or b"")))
                if path.startswith("simple/"):
                    self.send_header("Content-Type", "application/vnd.pypi.simple.v1+json")
                self.end_headers()
                self.wfile.write(body or b"")

            def log_message(self, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def publish(self, name, version, files, hidden=(), **manifest):
        """`hidden` fields stay in the tarball but not in registry metadata"""
        manifest = {"name": name, "version": version, **manifest}
        body = tarball(manifest, files)
        path = f"{name}/-/{name}-{version}.tgz"
        self.files[path] = body
        shown = {key: value for key, value in manifest.items() if key not in hidden}
        shown["dist"] = {
            "tarball": f"{self.url}/{path}",
            "shasum": hashlib.sha1(body).hexdigest(),
            "integrity": "sha512-" + base64.b64encode(hashlib.sha512(body).digest()).decode(),
        }
        self.packages.setdefault(name, {})[version] = shown
        self.tags[name] = version

    def answer(self, path):
        if path in self.files:
            return self.files[path]
        name, _, version = path.partition("/")
        versions = self.packages.get(name)
        if not versions:
            return None
        if version:
            return json.dumps(versions[version]).encode() if version in versions else None
        # old enough for every runner's minimum release age
        published = {key: "2020-01-01T00:00:00.000Z" for key in ("created", "modified", *versions)}
        document = {"name": name, "dist-tags": {"latest": self.tags[name]}, "versions": versions}
        return json.dumps({**document, "time": published}).encode()


class Host:
    """a throwaway home with its own caches, PATH and working directory"""

    def __init__(self, scratch, registry, nodget):
        self.root = pathlib.Path(tempfile.mkdtemp(dir=scratch))
        self.registry, self.nodget = registry, nodget
        self.work, self.bin = self.root / "work", self.root / "bin"
        for directory in (self.work, self.bin, self.root / "tmp"):
            directory.mkdir()
        (self.root / "agreed.toml").write_text("yes_flag = true\n")
        self.env = {
            "HOME": str(self.root),
            "TMPDIR": str(self.root / "tmp"),
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "NODGET_CACHE_DIR": str(self.root / "nodget"),
            "NODGET_HOME": str(self.root / "nodget-home"),
            "NODGET_RULES": str(self.root / "agreed.toml"),
            "NODGET_NPM_REGISTRY": registry.url,
            "npm_config_registry": f"{registry.url}/",
            "npm_config_update_notifier": "false",
            "pnpm_config_registry": f"{registry.url}/",
            "BUN_CONFIG_REGISTRY": f"{registry.url}/",
            "CI": "1",
        }

    def command(self, runner, spec, args=("ok",)):
        return {
            "nodget-npm": [self.nodget, "exec", spec, "--backend", "npm", "--yes", "--", *args],
            "nodget-pnpm": [self.nodget, "exec", spec, "--backend", "pnpm", "--yes", "--", *args],
            "npm": ["npm", "exec", "--yes", "--", spec, *args],
            "pnpm": ["pnpm", "dlx", spec, *args],
            "bun": ["bunx", spec, *args],
        }[runner]

    def run(self, command):
        requests = len(self.registry.requests)
        with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
            start = time.perf_counter()
            process = subprocess.Popen(
                command, cwd=self.work, env=self.env, stdin=subprocess.DEVNULL, stdout=out, stderr=err
            )
            _, status, usage = os.wait4(process.pid, 0)
            wall = (time.perf_counter() - start) * 1000
            process.returncode = os.waitstatus_to_exitcode(status)
            out.seek(0)
            err.seek(0)
            return {
                "code": process.returncode,
                "stdout": out.read().decode(errors="replace").strip(),
                "stderr": err.read().decode(errors="replace").strip(),
                "wall": wall,
                "user": usage.ru_utime * 1000,
                "sys": usage.ru_stime * 1000,
                "rss": usage.ru_maxrss / (1024 if sys.platform == "darwin" else 1),
                "requests": len(self.registry.requests) - requests,
            }

    def answer(self, command, typed):
        """run at a terminal, so a prompt appears and gets `typed`"""
        terminal, screen = pty.openpty()
        os.write(terminal, typed)
        process = subprocess.Popen(
            command, cwd=self.work, env=self.env, stdin=screen, stdout=screen, stderr=screen
        )
        os.close(screen)
        shown = b""
        while True:
            try:
                shown += os.read(terminal, 65536)
            except OSError:
                break
        os.close(terminal)
        process.wait()
        return process.returncode, shown.decode(errors="replace")

    def decoy(self, directory, name):
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / name
        path.write_text("#!/bin/sh\necho decoy\n")
        path.chmod(0o755)


def workload_registry(marker):
    registry = Registry()
    hook = f"echo ran >> '{marker}'"
    registry.publish("leaf", "1.0.0", {"index.js": "module.exports = 'leaf-1.0.0'\n"}, main="index.js")
    for version in ("1.0.0", "2.0.0"):
        text = f"'demo', '{version}', require('leaf')"
        registry.publish("demo", version, {"cli.js": cli(text)}, bin={"demo": "cli.js"}, dependencies={"leaf": "1.0.0"})
    registry.publish(
        "many", "1.0.0", {"a.js": cli("'alpha'"), "b.js": cli("'beta'")}, bin={"alpha": "a.js", "beta": "b.js"}
    )
    for name, hidden in (("hooked", ()), ("skewed", ("scripts",))):
        registry.publish(name, "1.0.0", {"cli.js": cli(f"'{name}', '1.0.0'")}, bin={name: "cli.js"})
        registry.publish(
            name, "2.0.0", {"cli.js": cli(f"'{name}', '2.0.0'")}, hidden,
            bin={name: "cli.js"}, scripts={"postinstall": hook},
        )
    return registry


def outcome(result):
    if result["code"] == 0:
        return result["stdout"].splitlines()[-1] if result["stdout"] else "(no output)"
    lines = (result["stderr"] + "\n" + result["stdout"]).splitlines()
    # npm ends with the path of its log, which says nothing and changes per run
    text = [line.strip() for line in lines if line.strip() and "complete log" not in line]
    return f"exit {result['code']}: {text[-1][:160] if text else '(no output)'}"


def check_runner(runner, scratch, nodget):
    # its own registry and marker, so moving a tag cannot reach another check
    marker = pathlib.Path(scratch) / f"hook-ran-{runner}"
    registry = workload_registry(marker)

    def host():
        return Host(scratch, registry, nodget)

    results = {}
    local = host()
    local.decoy(local.work / "node_modules" / ".bin", "demo")
    results["project_bin_named_like_target"] = outcome(local.run(local.command(runner, "demo")))
    results["project_bin_with_exact_version"] = outcome(local.run(local.command(runner, "demo@2.0.0")))
    on_path = host()
    on_path.decoy(on_path.bin, "demo")
    results["path_command_named_like_target"] = outcome(on_path.run(on_path.command(runner, "demo")))
    results["several_bins_none_matching"] = outcome((many := host()).run(many.command(runner, "many")))

    for name in ("hooked", "skewed"):
        marker.unlink(missing_ok=True)
        result = outcome((fresh := host()).run(fresh.command(runner, f"{name}@2.0.0")))
        results[f"{name}_install_script"] = f"{result} | script {'RAN' if marker.exists() else 'did not run'}"

    moving = host()
    registry.tags["demo"] = "1.0.0"
    moving.run(moving.command(runner, "demo@latest"))
    registry.tags["demo"] = "2.0.0"
    results["latest_after_tag_moved"] = outcome(moving.run(moving.command(runner, "demo@latest")))
    return results


# what 2.0.0 changes, and the text a person needs to see before saying yes
UPDATES = {
    "harmless": ({}, None),
    "publisher": ({"_npmUser": {"name": "someone-else"}}, "someone-else"),
    "command": ({"bin": {"tool": "other.js"}}, "other.js"),
    "dependency": ({"dependencies": {"leaf": "1.0.0"}}, "leaf"),
    "script": ({"scripts": {"postinstall": "exit 0"}}, "postinstall"),
    "hidden_script": ({"scripts": {"postinstall": "exit 0"}}, "postinstall"),
}


def check_update(case, scratch, nodget):
    """decline, then accept, the update of a working install"""
    change, signal = UPDATES[case]
    registry = workload_registry(pathlib.Path(scratch) / f"hook-ran-update-{case}")
    files = {"cli.js": cli("'tool', '1.0.0'")}
    plain = {"bin": {"tool": "cli.js"}, "_npmUser": {"name": "usual"}}
    registry.publish("tool", "1.0.0", files, **plain)
    host = Host(scratch, registry, nodget)
    installed = host.run([nodget, "install", "tool", "--as", "bench-tool", "--yes"])
    if installed["code"] != 0:
        raise SystemExit(f"could not install the {case} fixture: {outcome(installed)}")

    text = cli("'tool', '2.0.0'")
    hidden = ("scripts",) if case == "hidden_script" else ()
    registry.publish("tool", "2.0.0", {"cli.js": text, "other.js": text}, hidden, **{**plain, **change})
    home = host.root / "nodget-home"
    managed = [home / "installed" / "bench-tool.json", home / "bin" / "bench-tool"]
    before = [path.read_bytes() for path in managed]
    code, screen = host.answer([nodget, "update", "bench-tool"], b"n\n")
    kept = [path.read_bytes() for path in managed] == before
    update = host.run([nodget, "update", "bench-tool", "--yes"])
    return {
        "change_shown_before_deciding": signal in screen if signal else "publisher changed" not in screen.lower(),
        "screen_lines": len(screen.splitlines()),
        "declined": code != 0 and kept,
        "updated": update["code"] == 0,
        "tool_after": outcome(host.run([str(managed[1]), "ok"])),
    }


def run_checks(runners, scratch, nodget):
    # a busy shared host gets one runner at a time
    workers = 2 if os.getloadavg()[0] < (os.cpu_count() or 1) else 1
    with ThreadPoolExecutor(max_workers=workers) as pool:
        jobs = {runner: pool.submit(check_runner, runner, scratch, nodget) for runner in runners}
        updates = {name: pool.submit(check_update, name, scratch, nodget) for name in UPDATES}
        checks = {runner: job.result() for runner, job in jobs.items()}
        checks["nodget-update"] = {name: job.result() for name, job in updates.items()}
    return checks


def percentile(values, share):
    values = sorted(values)
    position = (len(values) - 1) * share
    low = int(position)
    high = min(low + 1, len(values) - 1)
    return values[low] + (values[high] - values[low]) * (position - low)


def summarise(samples):
    walls = [sample["wall"] for sample in samples]
    return {
        "min_ms": round(min(walls), 1),
        "p50_ms": round(percentile(walls, 0.5), 1),
        "max_ms": round(max(walls), 1),
        "n": len(samples),
        "cpu_user_ms": round(statistics.median(sample["user"] for sample in samples), 1),
        "cpu_sys_ms": round(statistics.median(sample["sys"] for sample in samples), 1),
        "max_rss_kb": round(max(sample["rss"] for sample in samples)),
        "registry_requests": max(sample["requests"] for sample in samples),
        "wall_samples_ms": [round(wall, 1) for wall in walls],
    }


def time_runners(runners, iterations, scratch, nodget):
    registry = workload_registry(pathlib.Path(scratch) / "hook-ran-timings")
    samples = {}
    # interleaved, so a load spike on a shared host hits every runner alike
    for _ in range(iterations):
        for runner in runners:
            host = Host(scratch, registry, nodget)
            for phase in ("cold", "warm"):
                result = host.run(host.command(runner, "demo@2.0.0"))
                if result["code"] != 0 or result["stdout"] != "demo 2.0.0 leaf-1.0.0 ok":
                    raise SystemExit(f"{runner} {phase} ran the wrong thing: {outcome(result)}\n{result['stderr']}")
                samples.setdefault(f"exec_{phase}_{runner}", []).append(result)
            shutil.rmtree(host.root, ignore_errors=True)
    return {name: summarise(values) for name, values in samples.items()}


def first_line(*command):
    try:
        return subprocess.run(command, capture_output=True, text=True, check=True).stdout.splitlines()[0]
    except (OSError, subprocess.CalledProcessError, IndexError):
        return "unknown"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--nodget", default=str(ROOT / "target/release/nodget"))
    parser.add_argument("--iterations", type=int, default=5)
    parser.add_argument("--output")
    parser.add_argument("--only", choices=("checks", "timings"))
    options = parser.parse_args()
    nodget = str(pathlib.Path(options.nodget).resolve(strict=True))
    runners = [runner for runner in RUNNERS if shutil.which({"bun": "bunx"}.get(runner, runner.split("-")[-1]))]

    load = os.getloadavg()[0]
    scratch = tempfile.mkdtemp(prefix="nodget-npm-bench-")
    try:
        checks = {} if options.only == "timings" else run_checks(runners, scratch, nodget)
        scenarios = {} if options.only == "checks" else time_runners(runners, options.iterations, scratch, nodget)
    finally:
        shutil.rmtree(scratch, ignore_errors=True)

    report = {
        "workload": WORKLOAD,
        "commit": first_line("git", "-C", str(ROOT), "rev-parse", "--short", "HEAD"),
        "nodget_sha256": hashlib.sha256(pathlib.Path(nodget).read_bytes()).hexdigest(),
        "timestamp": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "host": {
            "cores": os.cpu_count(),
            "load1_start": round(load, 2),
            "load1_end": round(os.getloadavg()[0], 2),
            "kernel": f"{platform.system()} {platform.release()}",
        },
        "versions": {tool: first_line(tool, "--version") for tool in ("node", "npm", "pnpm", "bun")},
        "checks": checks,
        "scenarios": scenarios,
    }
    rendered = json.dumps(report, indent=2) + "\n"
    if options.output:
        pathlib.Path(options.output).write_text(rendered)
    else:
        sys.stdout.write(rendered)


if __name__ == "__main__":
    main()
