#!/usr/bin/env python3
"""uses a packed Nodget the way somebody new to it would

usage: rehearse.py TARGET DIST PACKAGING

everything happens in a new home folder. tools come from the real npm, PyPI and
GitHub, and approvals are typed in a real terminal
"""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import traceback
import urllib.request
import zipfile

sys.path.insert(0, str(Path(__file__).parent))
import managers
from terminal import plain, typed

WINDOWS, MAC = sys.platform == "win32", sys.platform == "darwin"
OLD = "0.4.2"
OLD_SUMS = f"https://github.com/semyonfox/nodget/releases/download/v{OLD}"


class Person:
    """a new home folder, and nodget in it"""

    def __init__(self, name, target):
        self.target = target
        self.home = Path(tempfile.mkdtemp(prefix="nodget try ")).resolve() / name
        self.work = self.home / "work"
        self.work.mkdir(parents=True)
        self.bin = self.home / ".local" / "bin"
        self.bin.mkdir(parents=True)
        self.nodget = self.bin / ("nodget.exe" if WINDOWS else "nodget")
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(("NODGET_", "GITHUB_", "RUNNER_", "XDG_")) and key != "CI"}
        self.env |= {"HOME": str(self.home), "USERPROFILE": str(self.home), "TERM": "xterm-256color"}
        self.env["PATH"] = os.pathsep.join([str(self.home / ".nodget" / "bin"), str(self.bin), self.env["PATH"]])

    def unpack(self, archive):
        opened = zipfile.ZipFile(archive) if archive.suffix == ".zip" else tarfile.open(archive)
        with opened as files:
            files.extractall(self.home / "unpacked")
        found = [path for path in (self.home / "unpacked").rglob(self.nodget.name)]
        self.nodget.unlink(missing_ok=True)
        shutil.copy(found[0], self.nodget)
        shutil.rmtree(self.home / "unpacked")

    def alone(self, *args):
        return plain([str(self.nodget), *args], self.env, self.work)

    def says(self, answers, *args):
        return typed([str(self.nodget), *args], self.env, self.work, answers)

    def command(self, name, *args):
        """an installed command, started as a shell would"""
        found = shutil.which(name, path=self.env["PATH"])
        if not found or not Path(found).is_relative_to(self.home):
            return None, f"{name} is not on PATH"
        return plain([found, *args], self.env, self.work)


class Diary:
    def __init__(self, target):
        self.target, self.steps, self.failed = target, [], 0

    def step(self, name, good, output="", took=0.0):
        verdict = good if good in ("skipped", "seen") else "ok" if good else "FAILED"
        self.failed += verdict == "FAILED"
        self.steps.append({"step": name, "result": verdict, "seconds": round(took, 1), "output": output[-4000:]})
        print(f"{verdict:8}{name}  ({took:.1f} s)", flush=True)
        if verdict != "ok":
            print("\n".join("        " + line for line in output.strip().splitlines()[-40:]), flush=True)

    def expect(self, name, call, code, *wanted, never=()):
        started = time.monotonic()
        got, output = call()
        good = got == code and all(text in output for text in wanted) and not any(text in output for text in never)
        self.step(name, good, f"exit {got}, wanted {code}\n{output}", time.monotonic() - started)
        return good

    def save(self, path):
        path.write_text(json.dumps({"target": self.target, "steps": self.steps}, indent=1), encoding="utf-8")
        summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if summary:
            lines = [f"### {self.target}", "", "| Step | Result | Seconds |", "| --- | --- | --- |"]
            lines += [f"| {step['step']} | {step['result']} | {step['seconds']} |" for step in self.steps]
            with open(summary, "a", encoding="utf-8") as out:
                out.write("\n".join(lines) + "\n")


def approvals(diary, person):
    cow, hello = "npm:cowsay@1.6.0", "< moo >"
    run = ["run", cow, "--", "moo"]
    diary.expect("a script cannot start an unapproved tool", lambda: person.alone(*run), 10, never=[hello])
    diary.expect("--yes does not approve it either", lambda: person.alone("run", cow, "--yes", "--", "moo"), 10, never=[hello])
    diary.expect("no at the terminal", lambda: person.says(["n"], *run), 11, "you said no", never=[hello])
    diary.expect("enter alone is a no", lambda: person.says([""], *run), 11, never=[hello])
    diary.expect("a no saved nothing", lambda: person.alone(*run), 10, never=[hello])
    diary.expect("yes at the terminal", lambda: person.says(["y"], *run), 0, "Go ahead?", hello)
    diary.expect("then it needs no question", lambda: person.alone(*run), 0, hello)


def keeping(diary, person):
    diary.expect("install a tool", lambda: person.says(["y"], "install", "npm:prettier@3.0.0"), 0)
    diary.expect("its command works", lambda: person.command("prettier", "--version"), 0, "3.0.0")
    diary.expect("a script cannot update it", lambda: person.alone("install", "npm:prettier@3.3.0"), 10)
    diary.expect("update it", lambda: person.says(["y"], "install", "npm:prettier@3.3.0"), 0, "Different from 3.0.0")
    diary.expect("the new one runs", lambda: person.command("prettier", "--version"), 0, "3.3.0")
    diary.expect("undo", lambda: person.says(["y"], "undo", "prettier"), 0)
    diary.expect("the old one runs", lambda: person.command("prettier", "--version"), 0, "3.0.0")
    diary.expect("remove", lambda: person.says(["y"], "remove", "prettier"), 0)
    diary.expect("its command is gone", lambda: person.command("prettier", "--version"), None)


def other_sources(diary, person):
    diary.expect("install from PyPI", lambda: person.says(["y"], "install", "pypi:ruff@0.6.0"), 0)
    diary.expect("ruff works", lambda: person.command("ruff", "--version"), 0, "0.6.0")
    release = ["run", "release:BurntSushi/ripgrep", "--", "--version"]
    code, output = person.alone(*release)
    if code == 15 and "asking for a pause" in output:
        # sixty questions an hour, shared with everybody else on this runner's address
        diary.step("run a GitHub release", "skipped", output)
    else:
        diary.expect("run a GitHub release", lambda: person.says(["y"], *release), 0, "ripgrep ")
        diary.expect("run it again without asking", lambda: person.alone(*release), 0, "ripgrep ")
    source = person.home / "greet.git"
    source.mkdir()
    (source / "nodget.toml").write_text('schema = 1\nname = "greet"\nruntime = "node"\nentry = "greet.js"\n')
    (source / "greet.js").write_text('console.log("greetings " + process.argv.slice(2).join("+"))\n')
    for command in (["init", "--quiet", "--initial-branch=main"], ["add", "."], ["commit", "--quiet", "-m", "first"]):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.test", *command], cwd=source, check=True)
    tool = f"{source.as_uri().replace('%20', ' ')}@main"
    diary.expect("a script cannot start a Git tool", lambda: person.alone("run", tool, "--", "a b"), 10)
    diary.expect("install a Git tool", lambda: person.says(["y"], "install", tool), 0)
    diary.expect("the Git tool works", lambda: person.command("greet", "a b", "c"), 0, "greetings a b+c")


def fetch_old(person):
    name = f"nodget-v{OLD}-{person.target}" + (".zip" if WINDOWS else ".tar.gz")
    wanted = {}
    for file in ("SHA256SUMS", name):
        with urllib.request.urlopen(f"{OLD_SUMS}/{file}", timeout=60) as answer:
            wanted[file] = answer.read()
    if f"{hashlib.sha256(wanted[name]).hexdigest()}  {name}" not in wanted["SHA256SUMS"].decode():
        raise ValueError(f"{name} does not match its checksum")
    path = person.home / name
    path.write_bytes(wanted[name])
    person.unpack(path)


def from_the_old_one(diary, person, archive):
    if person.target.startswith("aarch64") and not MAC:
        diary.step(f"update from {OLD}", "skipped", f"{OLD} had no files for {person.target}")
        return
    fetch_old(person)
    diary.expect(f"{OLD} starts", lambda: person.alone("--version"), 0, OLD)
    if WINDOWS:
        # the old one could not install on Windows, so there is nothing to carry over
        diary.expect(f"{OLD} runs a package", lambda: person.alone("exec", "semver@7.6.0", "--yes", "--", "1.2.3"), 0, "1.2.3")
        person.unpack(archive)
        diary.expect("the new one starts in its place", lambda: person.alone("list"), 0)
        return
    diary.expect(f"{OLD} installs a tool", lambda: person.alone("install", "npm:semver@7.6.0", "--as", "sv", "--yes"), 0)
    old = person.home / "nodget-old"
    shutil.copy(person.nodget, old)
    person.unpack(archive)
    diary.expect("the new one lists it", lambda: person.alone("list"), 0, "sv")
    started = time.monotonic()
    code, output = person.command("sv", "1.2.3")
    diary.step("its old command, before updating it", "seen", f"exit {code}\n{output}", time.monotonic() - started)
    diary.expect("a script cannot move it over", lambda: person.alone("update", "sv"), 10)
    diary.expect("update moves it over", lambda: person.says(["y"], "update", "sv"), 0)
    diary.expect("its command works", lambda: person.command("sv", "1.2.3"), 0, "1.2.3")
    diary.expect("remove it before going back", lambda: person.alone("remove", "sv"), 0)
    person.nodget.unlink()
    shutil.copy(old, person.nodget)
    diary.expect(f"going back to {OLD}: it starts", lambda: person.alone("list"), 0)
    diary.expect(f"going back to {OLD}: installing again works", lambda: person.alone("install", "npm:semver@7.6.0", "--as", "sv", "--yes"), 0)
    diary.expect(f"going back to {OLD}: the command works", lambda: person.command("sv", "1.2.3"), 0, "1.2.3")


def uninstall(diary, person):
    """what docs/install.md says"""
    if WINDOWS:
        script = "Remove-Item -Recurse -Force ~/.nodget, ~/.cache/nodget, ~/.config/nodget, ~/.local/bin/nodget.exe -ErrorAction SilentlyContinue"
        code, output = plain(["powershell", "-NoProfile", "-Command", script], person.env, person.work)
    else:
        script = 'chmod -R u+w ~/.nodget 2>/dev/null; rm -rf ~/.nodget ~/.cache/nodget ~/.config/nodget ~/.local/bin/nodget'
        code, output = plain(["sh", "-c", script], person.env, person.work)
    left = [str(path.relative_to(person.home)) for path in person.home.rglob("*") if "nodget" in path.name and path.name != "nodget.toml" and "Homebrew" not in path.parts]
    diary.step("uninstall leaves nothing of Nodget", not left, f"exit {code}\n{output}\nleft: {left}")


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    target, dist, packaging = sys.argv[1], Path(sys.argv[2]).resolve(), Path(sys.argv[3]).resolve()
    diary = Diary(target)
    archive = next(path for path in dist.iterdir() if target in path.name)
    version = archive.name.removeprefix("nodget-v").split(f"-{target}")[0]
    listed = f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}" in (dist / "SHA256SUMS").read_text()
    diary.step("the checksum matches", listed)
    person = Person("new person", target)
    person.unpack(archive)
    diary.expect("it starts", lambda: person.alone("--version"), 0, version)
    if WINDOWS:
        # this machine has it, but a new Windows does not
        diary.step("it brings its own C library", b"vcruntime" not in person.nodget.read_bytes().lower())
    diary.expect("doctor", lambda: person.alone("doctor"), 0)
    parts = [
        lambda: approvals(diary, person),
        lambda: keeping(diary, person),
        lambda: other_sources(diary, person),
        lambda: managers.system_tools(diary, person),
        lambda: managers.warnings(diary, person),
        lambda: managers.entries(diary, person, dist, packaging, version),
        lambda: from_the_old_one(diary, Person("old hand", target), archive),
        lambda: uninstall(diary, person),
    ]
    for part in parts:
        try:
            part()
        except Exception:
            diary.step("the script itself", False, traceback.format_exc())
    diary.save(Path(f"tried-{target}.json"))
    print(f"\n{len(diary.steps)} steps, {diary.failed} failed")
    sys.exit(bool(diary.failed))


if __name__ == "__main__":
    main()
