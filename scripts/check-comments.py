#!/usr/bin/env python3
import argparse
import io
import json
from pathlib import Path
import re
import subprocess
import tokenize

BASELINE = Path("scripts/comment-baseline.json")
EXCLUDED_DIRS = {
    "fixtures", "generated", "migrations", "node_modules", "target",
    "third_party", "third-party", "vendor", "vendored",
}
GENERATED = re.compile(
    r"(?im)^\s*(?://+|/\*+|\*|#)\s*(?:@generated\b|do not edit\b|code generated\b|auto[- ]?generated\b)"
)
EXEMPT = re.compile(
    r"^(?:ADR-[0-9]{4}\b|"
    r"eslint-(?:enable|disable)\b|@ts-(?:expect-error|ignore|nocheck|check)\b|"
    r"nolint\b|pragma\b|shellcheck\b|noqa\b|type:\s*ignore\b|"
    r"fmt:\s*(?:on|off|skip)\b|rustfmt::skip\b)",
    re.IGNORECASE,
)
RUST = re.compile(
    r'\b(?:b|c)?r(?P<hashes>\#*)"(?s:.*?)"(?P=hashes)'
    r'|"(?:\\[\s\S]|[^"\\])*"'
    r"|'(?:\\(?:u\{[\da-fA-F_]+\}|x[\da-fA-F]{2}|[^\n])|[^'\\\n])'"
    r'|(?P<comment>//[^\n]*|/\*)'
)
LICENCE = re.compile(
    r"^(?:SPDX-License-Identifier:|Copyright\b|Licensed under\b|MIT License\b)",
    re.IGNORECASE,
)
BLOCK = re.compile(r'/\*|\*/')
HASH = re.compile(
    r'"""(?s:.*?)"""' r"|'''(?s:.*?)'''"
    r'|"(?:\\[\s\S]|[^"\\])*"'
    r"|'[^']*'"
    r'|(?P<comment>(?<![^\s;|&()])#[^\n]*)'
)


def comments(text, pattern):
    if pattern is None:
        for token in tokenize.generate_tokens(io.StringIO(text).readline):
            if token.type == tokenize.COMMENT:
                yield token.start[0], token.string
        return

    end = 0
    while match := pattern.search(text, end):
        end = match.end()
        if match.group("comment") is None:
            continue
        if match.group() == "/*":
            depth = 1
            for delimiter in BLOCK.finditer(text, end):
                depth += 1 if delimiter.group() == "/*" else -1
                if depth == 0:
                    end = delimiter.end()
                    break
            else:
                raise ValueError("unclosed Rust block comment")
        yield text.count("\n", 0, match.start()) + 1, text[match.start():end]


def comment_lines(text, pattern):
    if GENERATED.search("\n".join(text.splitlines()[:10])):
        return 0
    count = 0
    licence_end = 0
    for line, comment in comments(text, pattern):
        if line == 1 and comment.startswith("#!"):
            continue
        body = comment.lstrip("/#!* ").strip()
        span = len(comment.splitlines())
        if (line <= 5 and LICENCE.match(body)) or (licence_end and line == licence_end + 1):
            licence_end = line + span - 1
        elif not EXEMPT.match(body):
            count += span
    return count


def counts():
    tracked = subprocess.check_output(["git", "ls-files", "-z", "--cached"])
    attrs = subprocess.check_output(
        ["git", "check-attr", "--cached", "-z", "--stdin", "linguist-generated", "linguist-vendored"],
        input=tracked,
    ).decode().split("\0")
    ignored = {
        path for path, value in zip(attrs[::3], attrs[2::3])
        if value in {"set", "true"}
    }
    result = {}
    for entry in sorted(set(tracked.decode().split("\0")) - ignored - {""}):
        path = Path(entry)
        if path.is_symlink() or not path.is_file() or EXCLUDED_DIRS.intersection(path.parts):
            continue
        if {"generated", "gen"} & set(path.name.split(".")) or path.name.endswith("_generated.rs"):
            continue
        if path.suffix == ".rs":
            pattern = RUST
        elif path.suffix == ".py":
            pattern = None
        elif path.suffix in {".sh", ".toml", ".yaml", ".yml"} or ".githooks" in path.parts:
            pattern = HASH
        else:
            continue
        try:
            count = comment_lines(path.read_text(encoding="utf-8"), pattern)
        except (ValueError, tokenize.TokenError) as error:
            raise SystemExit(f"{path}: {error}") from error
        if count:
            result[entry] = count
    return result


def main():
    parser = argparse.ArgumentParser(description="Check the per-file comment baseline.")
    parser.add_argument("--update", action="store_true", help="write the current counts for review")
    args = parser.parse_args()
    actual = counts()
    if args.update:
        BASELINE.write_text(json.dumps(actual, indent=2) + "\n", encoding="utf-8")
        return 0

    expected = json.loads(BASELINE.read_text(encoding="utf-8"))
    mismatches = sorted(path for path in actual.keys() | expected.keys()
                        if actual.get(path) != expected.get(path))
    for path in mismatches:
        print(f"{path}: {actual.get(path, 0)} comment lines, baseline {expected.get(path, 0)}")
    if mismatches:
        print("Remove redundant comments or run python3 scripts/check-comments.py --update and review the baseline diff.")
    return bool(mismatches)


if __name__ == "__main__":
    raise SystemExit(main())
