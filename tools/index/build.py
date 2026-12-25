#!/usr/bin/env python3
"""builds the public search index that a Nodget registry hands out

usage: build.py --state DIR --output index.jsonl.gz [--pypi 15000] [--only npm,pypi,cargo,brew]

every answer is kept in --state, so a second run only asks for what is missing.
one request at a time per site, with pauses, because these are other people's
servers. one line of output is one package
"""

import argparse
import concurrent.futures
import gzip
import hashlib
import io
import json
from pathlib import Path
import re
import tarfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

AGENT = "nodget-index/1"
# what tools say about themselves. libraries come in through the popular lists
NPM_KEYWORDS = [
    "cli", "command-line", "terminal", "cli-app", "devtools", "developer-tools", "linter", "formatter",
    "bundler", "build-tool", "static-analysis", "code-generator", "scaffold", "test-runner", "testing",
    "mock-server", "http-server", "dev-server", "markdown", "pdf", "openapi", "graphql", "docker",
    "kubernetes", "aws", "git", "commit", "changelog", "release", "monorepo", "task-runner", "watch",
    "image", "optimize", "minify", "compress", "convert", "json", "yaml", "csv", "sql", "database",
    "migration", "deploy", "proxy", "tunnel", "security", "audit", "license", "dependencies", "benchmark",
    "performance", "accessibility", "seo", "screenshot", "scraper", "crawler", "download", "translate",
    "i18n", "spellcheck", "documentation", "docs", "diagram", "ai", "llm", "mcp", "agent", "chat",
    "transcribe", "video", "audio", "email", "encryption", "password", "calendar", "weather", "ssh", "log",
]


class Site:
    def __init__(self, state, pause):
        self.state, self.pause, self.last, self.lock = state, pause, 0.0, threading.Lock()

    def get(self, url, days=30):
        path = self.state / hashlib.sha256(url.encode()).hexdigest()
        if path.exists() and time.time() - path.stat().st_mtime < days * 86400:
            return path.read_bytes() or None
        for attempt in range(6):
            with self.lock:
                time.sleep(max(0.0, self.last + self.pause - time.monotonic()))
                self.last = time.monotonic()
            try:
                request = urllib.request.Request(url, headers={"User-Agent": AGENT, "Accept-Encoding": "gzip"})
                with urllib.request.urlopen(request, timeout=60) as answer:
                    body = answer.read()
                    if answer.headers.get("Content-Encoding") == "gzip":
                        body = gzip.decompress(body)
                path.write_bytes(body)
                return body
            except urllib.error.HTTPError as error:
                if error.code == 404:
                    path.write_bytes(b"")
                    return None
                if error.code not in (429, 500, 502, 503, 504):
                    print(f"{error.code} {url}", flush=True)
                    return None
            except (OSError, EOFError):
                pass
            time.sleep(5 * 2 ** attempt)
        print(f"gave up on {url}", flush=True)
        return None

    def json(self, url, days=30):
        body = self.get(url, days)
        return json.loads(body) if body else None


def person(value):
    # PyPI authors often write their email into the name
    return text(re.sub(r"<[^>]*>|\S+@\S+", "", str(value or "")).strip(), 60)


def text(value, limit=300):
    if not isinstance(value, str):
        return ""
    return " ".join(value.split())[:limit]


def line(origin, name, **fields):
    return {"o": origin, "n": name, **{key: value for key, value in fields.items() if value not in (None, "", [], {})}}


def retired(notice):
    # some old packages have true or an empty text there
    return (text(notice, 200) or "deprecated by its author") if notice else None


def repository(url):
    if isinstance(url, dict):
        url = url.get("url")
    if not isinstance(url, str):
        return ""
    match = re.search(r"(github\.com|gitlab\.com|codeberg\.org)[/:]([^/\s]+)/([^/\s#?]+)", url)
    if match:
        return f"https://{match[1]}/{match[2]}/{match[3].removesuffix('.git')}"
    return url if url.startswith("https://") else ""


def npm(state):
    site = Site(state, 1.2)
    found = {}

    def keep(item):
        package = item["package"]
        downloads = (item.get("downloads") or {}).get("monthly", 0)
        found[package["name"]] = line(
            "npm", package["name"], d=text(package.get("description")),
            k=[text(word, 40) for word in package.get("keywords") or [] if isinstance(word, str)][:15],
            w=(package.get("publisher") or {}).get("username"),
            r=repository((package.get("links") or {}).get("repository")),
            u=(package.get("date") or "")[:10], q=downloads,
        )

    for keyword in NPM_KEYWORDS:
        deep = 2000 if keyword in ("cli", "command-line", "terminal", "devtools") else 500
        for start in range(0, deep, 250):
            query = urllib.parse.urlencode({
                "text": f"keywords:{keyword}", "size": 250, "from": start,
                "popularity": "1.0", "quality": "0.0", "maintenance": "0.0",
            })
            page = site.json(f"https://registry.npmjs.org/-/v1/search?{query}")
            for item in (page or {}).get("objects", []):
                keep(item)
            if len((page or {}).get("objects", [])) < 250:
                break
        print(f"npm {keyword}: {len(found)}", flush=True)
    packument = site.json("https://registry.npmjs.org/npm-high-impact/latest")
    archive = tarfile.open(fileobj=io.BytesIO(site.get(packument["dist"]["tarball"])))
    popular = []
    for member in archive.getmembers():
        if member.name.endswith("lib/top.js"):
            popular = re.findall(r"^\s*'([^']+)',?$", archive.extractfile(member).read().decode(), re.M)
    print(f"npm popular: {len(popular)}", flush=True)
    order = {name: place for place, name in enumerate(popular)}
    for name in popular:
        found.setdefault(name, line("npm", name))
    ranked = sorted(found, key=lambda name: (order.get(name, len(order)), -found[name].get("q", 0)))

    # npm's search leaves retired packages out, so only a name's own page says it
    def described(name):
        entry = found[name]
        if "d" in entry or name.startswith("@types/"):
            return entry
        latest = registry.json(f"https://registry.npmjs.org/{name.replace('/', '%2F')}/latest")
        if not latest:
            return entry
        about, link, commands = latest.get("description"), latest.get("repository"), latest.get("bin")
        link = repository(link.get("url") if isinstance(link, dict) else link)
        words = [text(word, 40) for word in latest.get("keywords") or [] if isinstance(word, str)]
        return line(
            "npm", name, d=text(about if isinstance(about, str) else ""), k=words[:15], r=link,
            c=sorted(commands)[:8] if isinstance(commands, dict) else [name.split("/")[-1]] if commands else [],
            w=(latest.get("_npmUser") or {}).get("name"), x=retired(latest.get("deprecated")),
        )

    registry = Site(state, 0.12)
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        for place, entry in enumerate(pool.map(described, ranked[:len(popular)])):
            if place % 1000 == 0:
                print(f"npm details {place}", flush=True)
            found[ranked[place]] = entry
    for place, name in enumerate(ranked):
        found[name]["p"] = place + 1
        found[name].pop("q", None)
        yield found[name]


def pypi(state, count):
    site = Site(state, 0.12)
    top = site.json("https://hugovk.github.io/top-pypi-packages/top-pypi-packages.min.json")["rows"][:count]

    def one(numbered):
        place, project = numbered[0], numbered[1]["project"]
        body = site.json(f"https://pypi.org/pypi/{project}/json")
        if not body:
            return line("pypi", project, p=place + 1)
        info = body["info"]
        links = [info.get("home_page"), *(info.get("project_urls") or {}).values()]
        repo = next((found for found in map(repository, links) if "github.com" in found or "gitlab.com" in found), "")
        topics = [part.split(" :: ")[-1] for part in info.get("classifiers") or [] if part.startswith("Topic")]
        words = re.split(r"[,;\s]+", info.get("keywords") or "")[:15]
        console = "Environment :: Console" in (info.get("classifiers") or [])
        uploads = [item["upload_time"][:10] for item in body.get("urls") or []]
        return line(
            "pypi", info["name"], d=text(info.get("summary")),
            k=[word for word in [*words, *topics, "command-line" if console else ""] if word][:20],
            w=repo.split("/")[3] if repo.count("/") >= 4 else person(info.get("author")),
            r=repo, u=max(uploads, default=""), p=place + 1,
            x="its author marks it as inactive" if any("7 - Inactive" in part for part in info.get("classifiers") or []) else None,
        )

    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        for number, item in enumerate(pool.map(one, enumerate(top))):
            if number % 1000 == 0:
                print(f"pypi {number}", flush=True)
            yield item


def cargo(state):
    site = Site(state, 1.1)
    found = {}
    for category, pages in (
        ("command-line-utilities", 60), ("development-tools", 20), ("development-tools::cargo-plugins", 15),
        ("development-tools::testing", 6), ("development-tools::profiling", 4), ("text-processing", 8),
        ("filesystem", 6), ("multimedia", 6), ("visualization", 4), ("database", 6), ("network-programming", 6),
        ("web-programming::http-server", 4), ("compilers", 4), ("text-editors", 4), ("cryptography", 4),
    ):
        for page in range(1, pages + 1):
            query = urllib.parse.urlencode({"category": category, "sort": "downloads", "per_page": 100, "page": page})
            crates = (site.json(f"https://crates.io/api/v1/crates?{query}") or {}).get("crates", [])
            for crate in crates:
                repo = repository(crate.get("repository") or crate.get("homepage"))
                entry = found.setdefault(crate["id"], line(
                    "cargo", crate["id"], d=text(crate.get("description")), r=repo,
                    w=repo.split("/")[3] if repo.count("/") >= 4 else "",
                    u=(crate.get("updated_at") or "")[:10],
                ))
                entry["q"] = crate.get("recent_downloads") or 0
                entry.setdefault("k", []).append(category.split("::")[-1])
            if len(crates) < 100:
                break
        print(f"cargo {category}: {len(found)}", flush=True)
    for place, name in enumerate(sorted(found, key=lambda name: -found[name]["q"])):
        found[name].pop("q")
        found[name]["p"] = place + 1
        yield found[name]


def brew(state):
    site = Site(state, 1)
    installs = site.json("https://formulae.brew.sh/api/analytics/install-on-request/homebrew-core/90d.json", 1)["formulae"]
    counts = {name: int(rows[0]["count"].replace(",", "")) for name, rows in installs.items()}
    place = {name: number + 1 for number, name in enumerate(sorted(counts, key=lambda name: -counts[name]))}
    for formula in site.json("https://formulae.brew.sh/api/formula.json", 1):
        urls = formula.get("urls") or {}
        source = (urls.get("stable") or {}).get("url") or ""
        hosted = [formula.get("homepage"), (urls.get("head") or {}).get("url"), source]
        link = next((found for found in map(repository, hosted) if "github.com" in found or "gitlab.com" in found), "")
        link = link or repository(formula.get("homepage")) or ""
        # the same program where its authors publish it
        same = [f"npm:{name}" for name in re.findall(r"registry\.npmjs\.org/((?:@[^/]+/)?[^/]+)/-/", source)]
        if "files.pythonhosted.org" in source:
            same = ["pypi:" + re.sub(r"-[0-9][^/]*$", "", source.rsplit("/", 1)[-1]).replace("_", "-")]
        retired = formula.get("disabled") or formula.get("deprecated")
        reason = formula.get("disable_reason") or formula.get("deprecation_reason") or "deprecated"
        instead = formula.get("disable_replacement_formula") or formula.get("deprecation_replacement_formula")
        yield line(
            "brew", formula["name"], d=text(formula.get("desc")), a=formula["aliases"] + formula["oldnames"],
            c=(formula.get("executables") or [])[:12], r=link, w=link.split("/")[3] if link.count("/") >= 4 else "",
            p=place.get(formula["name"]), s=same, x=reason.replace("_", " ") if retired else None, i=[instead] if instead else [],
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--state", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--pypi", type=int, default=15000)
    parser.add_argument("--only", default="npm,pypi,cargo,brew")
    options = parser.parse_args()
    options.state.mkdir(parents=True, exist_ok=True)
    jobs = {"npm": lambda: npm(options.state), "pypi": lambda: pypi(options.state, options.pypi), "cargo": lambda: cargo(options.state), "brew": lambda: brew(options.state)}
    wanted = options.only.split(",")
    # different sites, so they can go at the same time
    with concurrent.futures.ThreadPoolExecutor(len(wanted)) as pool:
        parts = list(pool.map(lambda name: list(jobs[name]()), wanted))
    lines = [item for part in parts for item in part]
    with gzip.GzipFile(options.output, "wb", mtime=0) as out:
        head = {"schema": "nodget.index/1", "made": time.strftime("%Y-%m-%d"), "count": len(lines)}
        for item in [head, *lines]:
            out.write(json.dumps(item, ensure_ascii=False, separators=(",", ":")).encode() + b"\n")
    print(f"wrote {len(lines)} packages, {options.output.stat().st_size} bytes")


if __name__ == "__main__":
    main()
