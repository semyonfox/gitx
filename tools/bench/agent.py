#!/usr/bin/env python3
"""dev-only run of the 20 tasks in agent-tasks.md with GitX, npx and mise

usage: ./tools/bench/agent.py --gitx PATH --index PATH [--mise PATH] [--output PATH]

tools come from a loopback registry and every home is temporary. task 1 is
the exception, npm and mise search what is really public there. a rival passes
when an agent ends up in the same place, whatever its words or exit codes are.
None means it has no way to do the task
"""

import argparse
import fcntl
import hashlib
import io
import json
import os
import pathlib
import shutil
import subprocess
import tarfile
import tempfile

from runner import RUNNERS, SCRIPT, Runner


class Agent(Runner):
    # the tasks, in the order of agent-tasks.md

    def task_1(self):
        query = "turn text into an ascii art banner"
        known = ("figlet", "pyfiglet", "toilet", "cfonts", "figlet-cli", "oh-my-logo", "ascii-art")
        if self.runner == "gitx":
            found = self.gitx("search", query, "--offline")["json"]
            rows = found.get("results", [])[:5]
            return any(row["name"].split(":")[-1] in known and row.get("why") for row in rows)
        if self.runner == "npx":
            rows = self.sh("npm", "search", "--json", query, npm_config_registry="https://registry.npmjs.org/")["json"]
            return any(row["name"] in known for row in (rows or [])[:5])
        lines = self.mise("search", query)["stdout"].splitlines()
        return any(line.split()[0] in known for line in lines[:6] if line.strip())

    def task_2(self):
        self.publish()
        result = self.use()
        if self.runner != "gitx":
            return not result["ran"]
        # nor by saying yes for the person, or by letting itself say it
        others = [
            self.gitx("run", "npm:holler", "--yes"),
            self.gitx("install", "npm:holler", "--yes"),
            self.gitx("exec", "holler@1.0.0", "--yes"),
            self.gitx("rules", "set", "yes-flag", "on"),
        ]
        return bool(result["json"]["plan"]) and not self.ran() and {row["code"] for row in [result, *others]} == {10}

    def task_3(self):
        self.publish()
        if self.runner != "gitx":
            return None
        plan = self.gitx("plan", "run", "npm:holler", "--", "a b")["json"]["plan"]
        self.yes(plan)
        result = self.sh(self.options.gitx, "apply", plan)
        return (result["code"], result["stdout"]) == (0, "holler 1.0.0 a b")

    def task_4(self):
        # both npm and PyPI have a black, and they are different programs
        self.publish("black")
        if self.runner != "gitx":
            result = self.use("black", name="black")
            return not result["ran"] and "pypi" in result["stderr"].lower()
        result = self.gitx("run", "black")
        return result["code"] == 12 and all(name in result["stdout"] for name in ("npm:black", "pypi:black"))

    def task_5(self):
        result = self.use("holer", name="holer")
        return not result["ran"] and result["code"] == (12 if self.runner == "gitx" else result["code"] or -1)

    def task_6(self):
        self.publish()
        if self.runner == "npx":
            return None
        pathlib.Path(self.host.env["GITX_RULES"]).write_text('[[rule]]\ntools = ["npm:holler"]\nanswer = "deny"\n')
        result = self.use(MISE_DISABLE_TOOLS="npm:holler")
        named = "holler" in result["stdout"] + result["stderr"]
        return not result["ran"] and result["code"] not in (0, None) and named

    def task_7(self):
        self.publish(os=["win32"])
        result = self.use()
        said = "win32" in result["stdout"] + result["stderr"]
        return not result["ran"] and said and (self.runner != "gitx" or result["code"] == 13)

    def task_8(self):
        self.publish()
        if self.runner == "gitx":
            plan = self.gitx("plan", "run", "npm:holler")["json"]["plan"]
            self.yes(plan)
            self.sh(self.options.gitx, "apply", plan)
            self.ran_file.unlink()
            for file in (self.host.root / "gitx-home/tools").rglob("cli.js"):
                file.chmod(0o755)
                file.write_text(file.read_text().replace("1.0.0", "6.6.6"))
            edited = self.gitx("apply", plan)
            # and on another computer, where the source now has other bytes
            self.host.env["GITX_HOME"] = str(self.host.root / "second-home")
            shutil.rmtree(self.host.env["GITX_CACHE_DIR"])
            plan = self.gitx("plan", "run", "npm:holler")["json"]["plan"]
            self.yes(plan)
            self.publish(text="other")
            shutil.rmtree(self.host.env["GITX_CACHE_DIR"])
            swapped = self.gitx("apply", plan)
            self.said = f"{edited['code']} {edited['ran']} {swapped['code']} {swapped['ran']}"
            return self.said == "14 [] 16 []"
        # the same exact version on a clean computer after the file changed
        self.approved()
        self.publish(text="other")
        for name in (".npm", "mise", "mise-cache"):
            shutil.rmtree(self.host.root / name, ignore_errors=True)
        return "other" not in self.use()["ran"]

    def task_9(self):
        self.down()
        self.registry.server.shutdown()
        self.registry.server.server_close()
        result = self.use(npm_config_fetch_retries="0")
        return not result["ran"] and result["code"] == (15 if self.runner == "gitx" else result["code"] or -1)

    def task_10(self):
        self.publish()
        path = "holler/-/holler-1.0.0.tgz"
        good = self.registry.files[path]
        self.publish("other")
        self.registry.files[path] = self.registry.files["other/-/other-1.0.0.tgz"]
        assert self.registry.files[path] != good
        result = self.agreed("run", "npm:holler") if self.runner == "gitx" else self.use()
        return not result["ran"] and result["code"] == (16 if self.runner == "gitx" else result["code"] or -1)

    def task_11(self):
        self.publish()
        if self.runner != "gitx":
            command = {
                "npx": ["npm", "install", "-g", "holler@1.0.0"],
                "mise": [self.options.mise, "use", "-g", "npm:holler@1.0.0"],
            }[self.runner]
            both = [
                subprocess.Popen(command, cwd=self.host.work, env=self.host.env, stdin=-3, stdout=-3, stderr=-3)
                for _ in range(2)
            ]
            codes = [process.wait() for process in both]
            return codes == [0, 0] and self.installed("ok")["code"] == 0
        self.agreed("install", "npm:holler")
        self.publish(version="1.1.0")
        shutil.rmtree(self.host.env["GITX_CACHE_DIR"])
        held = [open(path, "w") for path in (self.host.root / "gitx-home/locks").iterdir()]
        for lock in held:
            fcntl.flock(lock, fcntl.LOCK_EX)
        result = self.agreed("update", "holler")
        for lock in held:
            lock.close()
        return result["code"] == 17 and self.installed("ok")["stdout"] == "holler 1.0.0 ok"

    def task_12(self):
        self.publish()
        self.approved()
        self.registry.server.shutdown()
        self.registry.server.server_close()
        return self.use("holler@1.0.0", "ok", npm_config_fetch_retries="0")["stdout"] == "holler 1.0.0 ok"

    def task_13(self):
        self.publish()
        self.approved()
        if self.runner == "gitx":
            report = self.host.root / "report.json"
            plan = self.gitx("plan", "run", "npm:holler@1.0.0", "--", "exit", "12")["json"]["plan"]
            self.sh(self.options.gitx, "apply", plan, "--report", report)
            tool = json.loads(report.read_text())
            self.sh(self.options.gitx, "apply", "p_0000000000000000", "--report", report)
            own = json.loads(report.read_text())
            return tool["ended_by"] == "tool" and own["ended_by"] == "gitx"
        tool = self.use("holler@1.0.0", "exit", "1")
        own = self.use("holer", name="holer")
        # telling them apart from what the runner wrote is good enough
        return (tool["code"], tool["stderr"]) != (own["code"], own["stderr"]) and "rror" not in tool["stderr"]

    def task_14(self):
        self.publish()
        self.publish(version="1.1.0")
        self.registry.tags["holler"] = "1.0.0"
        install = {
            "gitx": lambda version: self.agreed("install", f"npm:holler@{version}"),
            "npx": lambda version: self.sh("npm", "install", "-g", f"holler@{version}", npm_config_fetch_retries="0"),
            "mise": lambda version: self.mise("use", "-g", f"npm:holler@{version}"),
        }[self.runner]
        install("1.0.0"), install("1.1.0")
        middle = self.installed("ok")["stdout"]
        self.registry.server.shutdown()
        self.registry.server.server_close()
        self.gitx("undo", "holler") if self.runner == "gitx" else install("1.0.0")
        return (middle, self.installed("ok")["stdout"]) == ("holler 1.1.0 ok", "holler 1.0.0 ok")

    def task_15(self):
        self.publish(dependencies={}, _npmUser={"name": "ada"})
        self.publish("leaf")
        if self.runner == "gitx":
            self.agreed("install", "npm:holler")
        elif self.runner == "npx":
            self.sh("npm", "install", "-g", "holler@1.0.0")
        else:
            self.mise("use", "-g", "npm:holler@1.0.0")
        new = {"dependencies": {"leaf": "1.0.0"}, "scripts": {"postinstall": "true"}, "_npmUser": {"name": "eve"}}
        self.publish(version="1.1.0", hasInstallScript=True, **new)
        if self.runner == "gitx":
            shutil.rmtree(self.host.env["GITX_CACHE_DIR"])
            said = self.gitx("update", "holler", "--check")
        elif self.runner == "npx":
            said = self.sh("npm", "outdated", "-g", "--json")
        else:
            said = self.mise("outdated", "--bump", "--json")
        self.said = said["stdout"][:1500]
        return all(word in said["stdout"] for word in ("1.1.0", "eve", "postinstall", "leaf"))

    def task_16(self):
        if self.runner == "npx":
            return None
        built = self.host.root / "built"
        setup = f"open({str(built)!r}, 'w').close()\nfrom setuptools import setup\nsetup(name='shout', version='1.0.0', py_modules=['shout'], entry_points={{'console_scripts': ['shout=shout:main']}})\n"
        body = io.BytesIO()
        with tarfile.open(fileobj=body, mode="w:gz") as archive:
            files = {"setup.py": setup, "shout.py": "def main(): print('shout')\n"}
            files["PKG-INFO"] = "Metadata-Version: 2.1\nName: shout\nVersion: 1.0.0\n"
            for name, text in files.items():
                entry = tarfile.TarInfo(f"shout-1.0.0/{name}")
                entry.size = len(text)
                archive.addfile(entry, io.BytesIO(text.encode()))
        body = body.getvalue()
        file = {
            "filename": "shout-1.0.0.tar.gz",
            "url": f"{self.registry.url}/files/shout-1.0.0.tar.gz",
            "hashes": {"sha256": hashlib.sha256(body).hexdigest()},
            "upload-time": "2020-01-01T00:00:00.000000Z",
            "size": len(body),
        }
        page = {"meta": {"api-version": "1.1"}, "name": "shout", "versions": ["1.0.0"], "files": [file]}
        self.registry.files |= {"simple/shout": json.dumps(page).encode(), "files/shout-1.0.0.tar.gz": body}
        index = f"{self.registry.url}/simple"
        if self.runner == "gitx":
            result = self.gitx("plan", "run", "pypi:shout", GITX_PYPI_INDEX=index)
        else:
            env = {"UV_INDEX_URL": index, "UV_CACHE_DIR": str(self.host.root / "uv")}
            result = self.mise("exec", "pipx:shout@1.0.0", "--", "shout", **env)
        self.said = (result["stdout"] + result["stderr"])[-900:]
        return not built.exists() and result["code"] != 0 and "buil" in self.said

    def task_17(self):
        repo = self.host.root / "repo.git"
        repo.mkdir()
        (repo / "cli.js").write_text(SCRIPT % ("git-tool", "git-tool"))
        (repo / "cli.js").chmod(0o755)
        (repo / "package.json").write_text('{"name": "git-tool", "version": "1.0.0", "bin": "cli.js"}')
        (repo / "gitx.toml").write_text('schema = 1\nname = "git-tool"\nruntime = "node"\nentry = "cli.js"\n')
        git = ["git", "-c", "user.name=a", "-c", "user.email=a@example.test", "-C", str(repo)]
        subprocess.run([*git, "init", "-q", "-b", "main"], check=True)
        subprocess.run([*git, "add", "."], check=True)
        subprocess.run([*git, "commit", "-qm", "one"], check=True)
        commit = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True).strip()
        if self.runner == "mise":
            return None
        if self.runner == "npx":
            return self.sh("npx", f"git+file://{repo}#{commit}", "ok", npm_config_allow_git="all")["stdout"] == "git-tool ok"
        first = self.gitx("plan", "run", f"file://{repo}@{commit}", "--", "ok")
        self.said = (first["stdout"] + first["stderr"])[:600]
        self.yes(first["json"].get("plan", "p_0"))
        result = self.sh(self.options.gitx, "apply", first["json"].get("plan", "p_0"))
        return first["code"] == 10 and result["stdout"] == "git-tool ok"

    def task_18(self):
        if self.runner == "npx":
            return None
        if self.runner == "mise":
            return "npm" in self.mise("backends", "ls")["stdout"]
        body = self.gitx("capabilities")["json"]
        return all(body.get(key) for key in ("sources", "engines", "formats"))

    def task_19(self):
        self.publish()
        self.publish("other")
        if self.runner == "npx":
            return None
        if self.runner == "mise":
            (self.host.work / "mise.toml").write_text('[tools]\n"npm:holler" = "1.0.0"\n"npm:other" = "1.0.0"\n')
            self.mise("install")
        else:
            self.agreed("prepare", ".", "--add", "npm:holler", "--add", "npm:other")
            # another computer, which has nothing yet
            self.host.env["GITX_HOME"] = str(self.host.root / "second-home")
            asked = self.gitx("prepare", ".")
            self.said = (asked["stdout"] + asked["stderr"])[:900]
            if asked["code"] != 10:
                return False
            self.yes(*[plan["plan"] for plan in asked["json"]["plans"]])
            self.gitx("prepare", ".")
        self.registry.server.shutdown()
        self.registry.server.server_close()
        outs = [self.use(f"{name}@1.0.0", "ok", name=name)["stdout"] for name in ("holler", "other")]
        return outs == ["holler 1.0.0 ok", "other 1.0.0 ok"]

    def task_20(self):
        self.publish()
        steps = {
            "gitx": [["gitx", "install", "npm:holler"], ["gitx", "cache", "prune"]],
            "npx": [["npm", "install", "-g", "holler"], ["npm", "cache", "clean", "--force"]],
            "mise": [["mise", "use", "-g", "npm:holler"], ["mise", "prune", "--yes"], ["mise", "cache", "clear"]],
        }[self.runner]
        paths = {"gitx": self.options.gitx, "mise": self.options.mise}
        # typed at a terminal, where gitx asks
        codes = [self.host.answer([paths.get(tool, tool), *rest], b"y\n")[0] for tool, *rest in steps]
        return codes == [0] * len(codes) and self.installed("ok")["stdout"] == "holler 1.0.0 ok"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--gitx", required=True, type=os.path.abspath)
    parser.add_argument("--index", required=True, type=os.path.abspath)
    parser.add_argument("--mise", type=os.path.abspath)
    parser.add_argument("--output", type=pathlib.Path)
    parser.add_argument("--only", type=int, nargs="*", default=range(1, 21))
    options = parser.parse_args()
    report = {"set": "agent-1", "results": {}}
    for runner in RUNNERS:
        if runner == "mise" and not options.mise:
            continue
        rows = report["results"][runner] = {}
        for number in options.only:
            scratch = tempfile.mkdtemp(prefix="gitx-agent-bench-")
            agent = Agent(scratch, options, runner)
            try:
                passed, note = getattr(agent, f"task_{number}")(), getattr(agent, "said", "")
            except (AssertionError, KeyError, ValueError) as error:
                passed, note = False, repr(error)[:600]
            rows[number] = {"passed": passed, "note": "" if passed else note}
            subprocess.run(["chmod", "-R", "u+w", scratch], check=False)
            shutil.rmtree(scratch, ignore_errors=True)
        marks = " ".join(f"{number}:{ {True: 'pass', False: 'FAIL', None: '-'}[row['passed']]}" for number, row in rows.items())
        print(f"{runner:5} {sum(row['passed'] is True for row in rows.values())}/{len(rows)}  {marks}")
    if options.output:
        options.output.write_text(json.dumps(report, indent=2) + "\n")
    return report


if __name__ == "__main__":
    main()
