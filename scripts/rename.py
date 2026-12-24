#!/usr/bin/env python3
"""gives the project another name in one step

usage: rename.py NAME [--shown Name] [--check]

changes the command, folders, variables, types, files and docs. reports with a
date in their name keep the old one, because they describe what was measured
then. --check only says what would change. needs a clean tree, and cargo on
PATH for the formatting and lock file
"""

import argparse
from pathlib import Path
import re
import subprocess
import sys

OLD, SHOWN = "gitx", "GitX"
DATED = re.compile(r"-\d{4}-\d\d-\d\d\.md$")


def git(*words):
    return subprocess.run(["git", *words], capture_output=True, text=True, check=True).stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("name")
    parser.add_argument("--shown", help="how it is written in a sentence, NAME with a capital by default")
    parser.add_argument("--check", action="store_true")
    options = parser.parse_args()
    # it becomes a Rust crate, a variable prefix and a command, and this fits all of them
    if not re.fullmatch(r"[a-z][a-z0-9]{1,19}", options.name):
        sys.exit("a name is 2 to 20 small letters or digits, and starts with a letter")
    shown = options.shown or options.name.capitalize()
    if not re.fullmatch(r"[A-Za-z0-9]+", shown):
        sys.exit("the written form is one word, because file names use it")
    forms = {OLD: options.name, OLD.upper(): options.name.upper(), SHOWN: shown, OLD.capitalize(): options.name.capitalize()}

    def renamed(text):
        return re.sub(OLD, lambda match: forms.get(match[0], options.name), text, flags=re.IGNORECASE)

    if not options.check and git("status", "--porcelain"):
        sys.exit("commit or stash your changes first")
    if not options.check and subprocess.run(["cargo", "fmt", "--version"], capture_output=True, check=False).returncode:
        sys.exit("cargo fmt is needed, because names of another length move line breaks")
    own = Path(__file__).resolve()
    count = 0
    for name in git("ls-files", "-z").split("\0"):
        path = Path(name)
        if not name or DATED.search(name) or not path.is_file() or path.resolve() == own:
            continue
        try:
            before = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        after, target = renamed(before), renamed(name)
        if (after, target) == (before, name):
            continue
        count += 1
        if options.check:
            print(name if target == name else f"{name} -> {target}")
            continue
        path.write_text(after, encoding="utf-8", newline="")
        if target != name:
            Path(target).parent.mkdir(parents=True, exist_ok=True)
            git("mv", name, target)
    print(f"{count} files {'would change' if options.check else 'changed'}")
    if not options.check:
        subprocess.run(["cargo", "update", "--workspace", "--offline"], check=True)
        subprocess.run(["cargo", "fmt"], check=True)
        print("next: build and test, python3 scripts/check-comments.py --update, .githooks/pre-commit --tighten, then delete this script")


if __name__ == "__main__":
    main()
