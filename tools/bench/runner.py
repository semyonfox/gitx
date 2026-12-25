"""one tool runner in a home of its own, driven the way an agent would"""

import json
import pathlib

from npm import Host, Registry

RUNNERS = ("nodget", "npx", "mise")
# every tool writes to $RAN first, so code that ran cannot go unnoticed
SCRIPT = """#!/usr/bin/env node
const args = process.argv.slice(2)
require('fs').appendFileSync(process.env.RAN, '%s\\n')
if (args[0] === 'exit') process.exit(Number(args[1]))
console.log(['%s', ...args].join(' '))
"""


class Runner:
    def __init__(self, scratch, options, runner):
        self.scratch, self.options, self.runner = scratch, options, runner
        self.registry = Registry()
        self.registry.server.handle_error = lambda *_: None
        self.host = Host(scratch, self.registry, options.nodget)
        self.ran_file = self.host.root / "ran"
        self.bin = {"npx": self.host.root / "npm/bin", "mise": self.host.root / "mise/shims"}.get(
            runner, self.host.root / "nodget-home/bin"
        )
        self.host.env |= {
            "RAN": str(self.ran_file),
            "NODGET_RULES": str(self.host.root / "rules.toml"),
            "NODGET_INDEX": options.index,
            "NODGET_LOCK_WAIT_MS": "300",
            "npm_config_prefix": str(self.host.root / "npm"),
            "MISE_DATA_DIR": str(self.host.root / "mise"),
            "MISE_CACHE_DIR": str(self.host.root / "mise-cache"),
            "MISE_CONFIG_DIR": str(self.host.root / "mise-config"),
            "MISE_STATE_DIR": str(self.host.root / "mise-state"),
            "MISE_TRUSTED_CONFIG_PATHS": str(self.host.work),
        }

    def publish(self, name="holler", version="1.0.0", text=None, **manifest):
        text = text or f"{name} {version}"
        self.registry.publish(name, version, {"cli.js": SCRIPT % (text, text)}, bin={name: "cli.js"}, **manifest)

    def sh(self, *command, **env):
        kept = self.host.env
        self.host.env = {**kept, **env}
        try:
            result = self.host.run([str(part) for part in command])
        finally:
            self.host.env = kept
        result["ran"] = self.ran()
        try:
            result["json"] = json.loads(result["stdout"])
        except ValueError:
            result["json"] = {}
        return result

    def nodget(self, *args, **env):
        return self.sh(self.options.nodget, "--json", *args, **env)

    def agreed(self, *args):
        """as on a computer whose owner lets --yes approve"""
        rules = self.host.root / "agreed.toml"
        rules.write_text("yes_flag = true\n")
        return self.nodget(*args, "--yes", NODGET_RULES=str(rules))

    def mise(self, *args, **env):
        return self.sh(self.options.mise, *args, **env)

    def use(self, spec="holler@1.0.0", *args, name="holler", **env):
        """run a tool once, the way each runner is told to by its own help"""
        if self.runner == "npx":
            return self.sh("npx", spec, *args, **env)
        if self.runner == "mise":
            return self.mise("exec", f"npm:{spec}", "--", name, *args, **env)
        return self.nodget("run", f"npm:{spec}", "--", *args, **env)

    def yes(self, *plans):
        return self.host.answer([self.options.nodget, "approve", *plans], b"y\n" * len(plans))

    def approved(self, spec="holler@1.0.0"):
        if self.runner == "nodget":
            self.yes(self.nodget("plan", "run", f"npm:{spec}")["json"]["plan"])
        first = self.use(spec, "ok")
        assert first["code"] == 0, first["stderr"]
        self.ran_file.unlink()

    def installed(self, *args):
        return self.sh(self.bin / "holler", *args)

    def ran(self):
        return self.ran_file.read_text().split("\n")[:-1] if self.ran_file.exists() else []

    def down(self):
        self.registry.answer = lambda path: None
