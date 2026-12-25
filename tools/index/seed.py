#!/usr/bin/env python3
"""makes data/seed.jsonl.gz, the well-known tools Nodget can find with no network
and the widely used packages their authors retired,
and data/names.gz, the most used names of each source in order

usage: mise registry --json > registry.json && seed.py registry.json index.jsonl.gz

names, aliases and links come from mise's registry, which is MIT licensed,
copyright Jeff Dickey. the most used commands on npm, PyPI and crates.io come
from the index build.py made. Homebrew is left out because Nodget reads its own
list when online
"""

import gzip
import json
from pathlib import Path
import re
import sys

# how far down each source's list a command still counts as well known
DEEP = {"npm": 20000, "pypi": 6000, "cargo": 5000}
# names worth protecting from slips and lookalikes, commands or not
POPULAR = {"npm": 12000, "pypi": 4000, "cargo": 2000}
ORIGINS = {"npm": "npm", "pipx": "pypi", "pypi": "pypi", "cargo": "cargo", "go": "go"}


def main():
    found = {}
    for entry in json.loads(Path(sys.argv[1]).read_text(encoding="utf-8")):
        tools, repository = [], ""
        for backend in entry["backends"]:
            kind, _, name = re.sub(r"\[.*", "", backend).partition(":")
            if kind in ORIGINS:
                tools.append(f"{ORIGINS[kind]}:{name}")
            elif kind in ("aqua", "github") and name.count("/") >= 1 and "." not in name.split("/")[0]:
                repository = repository or "/".join(name.split("/")[:2])
        if repository:
            tools.append(f"release:{repository}")
        if not tools:
            continue
        origin, _, name = tools[0].partition(":")
        line = found.setdefault(tools[0], {"o": origin, "n": name, "d": entry.get("description") or "", "a": []})
        line["a"] = sorted({*line["a"], entry["short"], *entry.get("aliases", [])})
        line["c"] = entry.get("bins") or []
        if repository:
            line |= {"r": f"https://github.com/{repository}", "w": repository.split("/")[0]}
        if len(tools) > 1:
            line["s"] = list(dict.fromkeys(tools[1:]))
    with gzip.open(sys.argv[2], "rt", encoding="utf-8") as index:
        for entry in map(json.loads, list(index)[1:]):
            words = {word.lower() for word in entry.get("k", [])}
            command = entry.get("c") or words & {"cli", "cli-app", "command-line", "command-line-utilities"}
            tool = f"{entry['o']}:{entry['n']}"
            if entry.get("x") and entry["o"] != "brew":
                found[tool] = {**found.get(tool, {}), **{key: entry[key] for key in ("o", "n", "p", "x")}}
                continue
            if not command or not entry.get("d") or entry.get("p", 1e9) > DEEP.get(entry["o"], 0):
                continue
            kept = found.get(tool, {"a": [], "c": [], "s": []})
            entry = {key: value for key, value in entry.items() if key != "u"}
            entry["d"] = entry["d"][:160]
            entry["k"] = entry.get("k", [])[:8]
            entry["a"] = sorted({*entry.get("a", []), *kept["a"]} - {entry["n"]})
            entry["c"] = sorted({*entry.get("c", []), *(kept.get("c") or [])})
            entry["s"] = kept.get("s", [])
            found[tool] = entry
    out = Path(__file__).resolve().parents[2] / "data" / "seed.jsonl.gz"
    with gzip.GzipFile(out, "wb", compresslevel=9, mtime=0) as file:
        for line in found.values():
            kept = {key: value for key, value in line.items() if value}
            file.write(json.dumps(kept, ensure_ascii=False, separators=(",", ":")).encode() + b"\n")
    out_names = Path(__file__).resolve().parents[2] / "data" / "names.gz"
    with gzip.open(sys.argv[2], "rt", encoding="utf-8") as index:
        used = [(entry["o"], entry["p"], entry["n"]) for entry in map(json.loads, list(index)[1:]) if entry.get("p")]
    with gzip.GzipFile(out_names, "wb", compresslevel=9, mtime=0) as file:
        for origin, most in POPULAR.items():
            names = [name for _, _, name in sorted(entry for entry in used if entry[0] == origin)][:most]
            file.write("\n".join([f"[{origin}]", *names, ""]).encode())
    print(f"{len(found)} tools, {out.stat().st_size} bytes")


if __name__ == "__main__":
    main()
