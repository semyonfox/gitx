#!/usr/bin/env python3
"""dev-only scoring of tool search on a fixed task list

usage: run.py run --engine nodget|nodget-old|mise|npm --bin PATH --output FILE [--split tune|held|all] [--only ID] [--pace SECONDS] [-- EXTRA...]
       run.py score FILE...

`run` keeps every raw answer, so scoring can change without searching again.
an engine only gets credit for noticing a missing or retired name when it says
so, because a plain list of other tools looks the same as a match
"""

import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import time

TASKS = Path(__file__).with_name("tasks.tsv")


def tasks():
    for line in TASKS.read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            yield line.split("\t")


def command(engine, binary, query, extra):
    if engine == "nodget":
        return [binary, "search", query, "--json", *extra]
    if engine == "nodget-old":
        return [binary, "search", query, "--format", "json", *extra]
    if engine == "mise":
        return [binary, "search", "--no-header", query, *extra]
    return [binary, "search", query, "--json", "--searchlimit=20", *extra]


def parse(engine, output):
    if engine == "mise":
        names = [line.split()[0] for line in output.splitlines() if line.strip()]
        return {"status": None, "names": names}
    try:
        data = json.loads(output)
    except json.JSONDecodeError:
        return {"status": "error", "names": []}
    if engine == "npm":
        return {"status": None, "names": [item["name"] for item in data] if isinstance(data, list) else []}
    results = data.get("results", [])
    return {
        "status": data.get("status"),
        "names": [item["name"] for item in results],
        "flags": [bool(item.get("lookalike_of")) for item in results],
    }


def run(options, extra):
    rows = []
    for task, kind, split, query, expected in tasks():
        if options.split not in ("all", split) or not task.startswith(options.only):
            continue
        started = time.monotonic()
        done = subprocess.run(
            command(options.engine, options.bin, query, extra),
            capture_output=True, text=True, timeout=120, check=False,
        )
        elapsed = (time.monotonic() - started) * 1000
        rows.append({
            "id": task, "kind": kind, "split": split, "query": query, "expected": expected,
            "ms": round(elapsed, 1), "exit": done.returncode, **parse(options.engine, done.stdout),
        })
        time.sleep(options.pace)
    Path(options.output).write_text(json.dumps({
        "engine": options.engine, "extra": extra, "load1": os.getloadavg()[0], "rows": rows,
    }, indent=1), encoding="utf-8")


def plain(name):
    name = name.lower()
    if ":" in name:
        name = name.split(":", 1)[1]
    return {name, name.rsplit("/", 1)[-1]} if not name.startswith("@") else {name}


def rank(row, wanted):
    for position, name in enumerate(row["names"]):
        if plain(name) & wanted:
            return position + 1
    return None


def passed(row):
    label, _, answers = row["expected"].rpartition(":") if row["kind"] in ("missing", "unclear") else ("", "", row["expected"])
    place = rank(row, {answer.lower() for answer in answers.split("|") if answer})
    first_five = place is not None and place <= 5
    kind = row["kind"]
    if kind == "need":
        return first_five
    if kind == "missing":
        return row["status"] == {"none": "no_such_name", "retired": "retired"}[label]
    if kind == "unclear":
        return first_five if label == "many" else (row["status"] == "nothing_good" or not row["names"])
    if kind in ("lookalike", "exact"):
        return place == 1
    if kind == "typo":
        return place == 1
    return first_five


def score(paths):
    for path in paths:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
        print(f"\n{path}  engine {data['engine']}")
        groups = {}
        current = {task[0]: task for task in tasks()}
        for row in data["rows"]:
            _, kind, row["split"], _, row["expected"] = current[row["id"]]
            if kind == "unclear":
                kind = "nothing" if row["expected"].startswith("none") else "several"
            groups.setdefault((kind, row["split"]), []).append(row)
        for kind in sorted({key[0] for key in groups}):
            parts = []
            for split in ("tune", "held"):
                rows = groups.get((kind, split), [])
                if rows:
                    good = sum(passed(row) for row in rows)
                    parts.append(f"{split} {good}/{len(rows)}")
            print(f"  {kind:<10} {'  '.join(parts)}")
        times = sorted(row["ms"] for row in data["rows"])
        p95 = times[min(len(times) - 1, int(len(times) * 0.95))]
        print(f"  time       median {statistics.median(times):.0f} ms, 95th {p95:.0f} ms, load {data['load1']:.1f}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    runner = commands.add_parser("run")
    runner.add_argument("--engine", choices=("nodget", "nodget-old", "mise", "npm"), required=True)
    runner.add_argument("--bin", required=True)
    runner.add_argument("--output", required=True)
    runner.add_argument("--split", choices=("tune", "held", "all"), default="all")
    runner.add_argument("--pace", type=float, default=0)
    runner.add_argument("--only", default="", help="start of the ids to ask, such as nothing")
    scorer = commands.add_parser("score")
    scorer.add_argument("files", nargs="+")
    arguments = sys.argv[1:]
    extra = []
    if "--" in arguments:
        cut = arguments.index("--")
        arguments, extra = arguments[:cut], arguments[cut + 1:]
    options = parser.parse_args(arguments)
    if options.command == "run":
        run(options, extra)
    else:
        score(options.files)


if __name__ == "__main__":
    main()
