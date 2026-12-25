#!/usr/bin/env python3
"""packs the built programs into the files people download

usage: pack.py PROGRAMS DIST PACKAGING

PROGRAMS has one folder per platform, called nodget-TARGET. DIST gets one archive
per platform and SHA256SUMS. PACKAGING gets the Homebrew formula and the winget
manifests for exactly these archives. nothing is sent anywhere
"""

import gzip
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import time
import zipfile

HERE = Path(__file__).parent
ROOT = HERE.parent.parent
LICENCE = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense)", re.I)
# compiled in, but not a crate, so cargo does not know about them
DATA = """data/seed.jsonl.gz holds names, aliases and links from mise's registry
(https://github.com/jdx/mise):

MIT License

Copyright (c) Jeff Dickey

{mit}
Package names, one-line descriptions and commands in data/seed.jsonl.gz and
data/names.gz were written by the packages' own authors and read from npm,
PyPI and crates.io.

SQLite, which libsqlite3-sys compiles in, is in the public domain:
https://sqlite.org/copyright.html
"""


def run(*command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True, text=True).stdout


def compiled_in(target):
    """the crates that end up in the program, without build tools and macros"""
    data = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target))
    packages = {package["id"]: package for package in data["packages"]}
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
    root, seen = data["resolve"]["root"], set()
    waiting = [root]
    while waiting:
        found = waiting.pop()
        kinds = {kind for part in packages[found]["targets"] for kind in part["kind"]}
        if found in seen or "proc-macro" in kinds:
            continue
        seen.add(found)
        for needed in nodes[found]["deps"]:
            if any(kind["kind"] is None for kind in needed["dep_kinds"]):
                waiting.append(needed["pkg"])
    seen.remove(root)
    return sorted((packages[found] for found in seen), key=lambda package: (package["name"], package["version"]))


def licences(crates):
    texts, without = {}, []
    for crate in crates:
        folder = Path(crate["manifest_path"]).parent
        files = [path for path in sorted(folder.iterdir()) if path.is_file() and LICENCE.search(path.name)]
        files += [path for sub in folder.iterdir() if sub.is_dir() and LICENCE.fullmatch(sub.name.rstrip("sS"))
                  for path in sorted(sub.rglob("*")) if path.is_file()]
        for path in files:
            text = path.read_text(encoding="utf-8", errors="replace").strip()
            texts.setdefault(text, []).append(f"{crate['name']} {crate['version']}")
        if not files:
            without.append(crate)
    mit = (ROOT / "LICENSE").read_text(encoding="utf-8").split("\n\n", 2)[2]
    parts = ["Nodget contains the work below. Nodget itself is under the MIT licence, in LICENSE.\n"]
    parts += [f"{crate['name']} {crate['version']}  {crate['license'] or 'see its text'}  {crate['repository'] or ''}".rstrip()
              for crate in crates]
    parts += ["", rule("Bundled lists and SQLite"), DATA.format(mit=mit)]
    parts += [rule("The Rust standard library"),
              "MIT OR Apache-2.0, copyright The Rust Project Contributors.\nThe licences of what it contains are in rust-standard-library.html.\n"]
    for text, names in texts.items():
        parts += [rule(", ".join(sorted(set(names)))), text, ""]
    for crate in without:
        owner = ", ".join(crate["authors"]) or f"the {crate['name']} contributors"
        if "MIT" not in crate["license"]:
            sys.exit(f"{crate['name']} has no licence text and is not MIT: {crate['license']}")
        parts += [rule(f"{crate['name']} {crate['version']}"), f"MIT License\n\nCopyright (c) {owner}\n\n{mit}"]
    return "\n".join(parts) + "\n"


def rule(title):
    return f"{'=' * 72}\n{title}\n{'=' * 72}"


def parts_list(crates, version, target, commit):
    """CycloneDX, which vulnerability scanners read"""
    lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    sums = dict(((name, number), found) for name, number, found in re.findall(
        r'name = "([^"]+)"\nversion = "([^"]+)"\nsource = [^\n]+\nchecksum = "([0-9a-f]{64})"', lock))
    return {
        "bomFormat": "CycloneDX", "specVersion": "1.5", "version": 1,
        "metadata": {"component": {
            "type": "application", "name": "nodget", "version": version,
            "properties": [{"name": "target", "value": target}, {"name": "commit", "value": commit}]}},
        "components": [{
            "type": "library", "name": crate["name"], "version": crate["version"],
            "purl": f"pkg:cargo/{crate['name']}@{crate['version']}",
            "licenses": [{"expression": crate["license"].replace("/", " OR ")}] if crate["license"] else [],
            "hashes": [{"alg": "SHA-256", "content": sums[crate["name"], crate["version"]]}],
        } for crate in crates],
    }


def archive(path, folder, files, stamp):
    """the same input gives the same bytes"""
    if path.suffix == ".zip":
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as out:
            for name, body, _ in files:
                entry = zipfile.ZipInfo(f"{folder}/{name}", time.gmtime(stamp)[:6])
                entry.compress_type = zipfile.ZIP_DEFLATED
                entry.external_attr = 0o644 << 16
                out.writestr(entry, body)
        return
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as out:
        for name, body, mode in files:
            entry = tarfile.TarInfo(f"{folder}/{name}")
            entry.size, entry.mode, entry.mtime = len(body), mode, stamp
            out.addfile(entry, io.BytesIO(body))
    path.write_bytes(gzip.compress(raw.getvalue(), 9, mtime=stamp))


def main():
    programs, dist, packaging = map(Path, sys.argv[1:4])
    dist.mkdir(parents=True)
    (packaging / "winget").mkdir(parents=True)
    version = re.search(r'^version = "([^"]+)"', (ROOT / "Cargo.toml").read_text(encoding="utf-8"), re.M)[1]
    commit, stamp = run("git", "log", "-1", "--format=%H %ct").split()
    library = Path(run("rustc", "--print", "sysroot").strip()) / "share/doc/rust/COPYRIGHT-library.html"
    fill = {"version": version}
    for source in sorted(programs.iterdir()):
        target = source.name.removeprefix("nodget-")
        program = "nodget.exe" if "windows" in target else "nodget"
        crates = compiled_in(target)
        files = [
            (program, (source / program).read_bytes(), 0o755),
            ("LICENSE", (ROOT / "LICENSE").read_bytes(), 0o644),
            ("THIRD-PARTY.txt", licences(crates).encode(), 0o644),
            ("rust-standard-library.html", library.read_bytes(), 0o644),
            ("nodget.cdx.json", json.dumps(parts_list(crates, version, target, commit), indent=1).encode(), 0o644),
            ("BUILD.txt", (source / "BUILD.txt").read_bytes(), 0o644),
        ]
        folder = f"nodget-v{version}-{target}"
        path = dist / (folder + (".zip" if "windows" in target else ".tar.gz"))
        archive(path, folder, files, int(stamp))
        fill[target] = hashlib.sha256(path.read_bytes()).hexdigest()
        print(f"{path.name}  {path.stat().st_size:,} bytes  {len(crates)} crates")
    (dist / "SHA256SUMS").write_text("".join(
        f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n" for path in sorted(dist.iterdir())))
    for template in sorted((HERE / "entries").iterdir()):
        text = template.read_text(encoding="utf-8")
        missing = set(re.findall(r"\{\{([\w-]+)\}\}", text)) - set(fill)
        if missing:
            print(f"no {template.name}, because these were not built: {', '.join(sorted(missing))}")
            continue
        text = re.sub(r"\{\{([\w-]+)\}\}", lambda found: fill[found[1]], text)
        folder = packaging / "winget" if template.suffix == ".yaml" else packaging
        (folder / template.name).write_text(text, encoding="utf-8")


if __name__ == "__main__":
    main()
