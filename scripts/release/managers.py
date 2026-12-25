"""Homebrew, winget, and what macOS and Windows think of an unsigned program"""

import functools
import http.server
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading

from terminal import plain, typed

WINDOWS, MAC = sys.platform == "win32", sys.platform == "darwin"
TAP = "nodgettry/tap"


def system_tools(diary, person):
    """Nodget hands these over, after the same yes"""
    if MAC:
        tool, name, words = "brew:hello", "hello", "Hello, world!"
    elif WINDOWS and shutil.which("winget"):
        tool, name, words = "winget:jqlang.jq", "jq", ""
    else:
        diary.step("system package manager", "skipped", "nothing here that works without a password")
        return
    diary.expect(f"a script cannot install {tool}", lambda: person.alone("install", tool), 10)
    diary.expect(f"no to {tool}", lambda: person.says(["n"], "install", tool), 11, "you said no")
    # winget may ask about its own terms after ours
    diary.expect(f"yes to {tool}", lambda: person.says(["y", "y", "y"], "install", tool), 0, "hand over")
    if MAC:
        diary.expect("it works", lambda: plain([name], person.env, person.work), 0, words)
        plain(["brew", "uninstall", name], person.env, person.work)
    else:
        diary.expect("winget has it", lambda: plain(["winget", "list", "--id", "jqlang.jq", "--exact", "--accept-source-agreements"], person.env, person.work), 0, "jqlang.jq")
        plain(["winget", "uninstall", "--id", "jqlang.jq", "--exact"], person.env, person.work)


def warnings(diary, person):
    """not pass or fail. this is what the install page has to tell people"""
    def note(name, command, timeout=60):
        code, output = plain(command, person.env, person.work, timeout)
        diary.step(name, "seen", f"exit {code}\n{output}")

    if MAC:
        marked = person.home / "from-a-browser"
        shutil.copy(person.nodget, marked)
        note("how it is signed", ["codesign", "-dv", "--verbose=2", str(person.nodget)])
        note("is Gatekeeper on here", ["spctl", "--status"])
        note("what Gatekeeper says", ["spctl", "--assess", "--type", "execute", "--verbose=4", str(person.nodget)])
        note("marked as downloaded by a browser", ["xattr", "-w", "com.apple.quarantine", "0081;00000000;Safari;", str(marked)])
        note("starting that one", [str(marked), "--version"], 20)
        note("taking the mark off", ["xattr", "-d", "com.apple.quarantine", str(marked)])
        note("starting it again", [str(marked), "--version"], 20)
        marked.unlink()
    if WINDOWS:
        marked = person.home / "from-a-browser.exe"
        shutil.copy(person.nodget, marked)
        Path(f"{marked}:Zone.Identifier").write_text("[ZoneTransfer]\r\nZoneId=3\r\n")
        note("marked as downloaded, started in a terminal", [str(marked), "--version"])
        marked.unlink()
        note("is Defender on here", ["powershell", "-NoProfile", "-Command", "Get-MpComputerStatus | Select-Object AMRunningMode, AntivirusEnabled, AntivirusSignatureLastUpdated | Format-List"])
        note("Defender scans it", [r"C:\Program Files\Windows Defender\MpCmdRun.exe", "-Scan", "-ScanType", "3", "-File", str(person.nodget), "-DisableRemediation"], 120)


def entries(diary, person, dist, packaging, version):
    if MAC:
        homebrew(diary, person, dist, packaging)
    if WINDOWS and shutil.which("winget"):
        winget(diary, person, dist, packaging, version)


def homebrew(diary, person, dist, packaging):
    env = {**person.env, "HOMEBREW_NO_AUTO_UPDATE": "1", "HOMEBREW_NO_INSTALL_CLEANUP": "1",
           "HOMEBREW_CACHE": tempfile.mkdtemp()}

    def brew(*args):
        return lambda: plain(["brew", *args], env, person.work, 400)

    diary.expect("make a tap", brew("tap-new", "--no-git", TAP), 0)
    folder = Path(subprocess.run(["brew", "--repository", TAP], env=env, capture_output=True, text=True).stdout.strip())
    text = (packaging / "nodget.rb").read_text()
    # the release does not exist yet, so the same files come from this disk
    local = re.sub(r"https://github\.com/semyonfox/nodget/releases/download/v[^/]+/", f"file://{dist}/", text)
    (folder / "Formula").mkdir(exist_ok=True)
    (folder / "Formula" / "nodget.rb").write_text(local)
    diary.expect("brew install", brew("install", f"{TAP}/nodget"), 0)
    diary.expect("brew test", brew("test", f"{TAP}/nodget"), 0)
    installed = Path(subprocess.run(["brew", "--prefix"], env=env, capture_output=True, text=True).stdout.strip()) / "bin/nodget"
    for name, command in (("marks on the one Homebrew installed", ["xattr", "-l", str(installed)]),):
        code, output = plain(command, env, person.work)
        diary.step(name, "seen", f"exit {code}\n{output or 'none'}")
    diary.expect("yes at a terminal, with the one Homebrew installed", lambda: typed(
        [installed, "run", "npm:cowsay@1.5.0", "--", "moo"], env, person.work, ["y"]), 0, "< moo >")
    diary.expect("brew uninstall", brew("uninstall", "nodget"), 0)
    (folder / "Formula" / "nodget.rb").write_text(text)
    diary.expect("brew style", brew("style", f"{TAP}/nodget"), 0)
    diary.expect("brew trust", brew("trust", "--formula", f"{TAP}/nodget"), 0)
    diary.expect("brew audit", brew("audit", "--strict", f"{TAP}/nodget"), 0)
    plain(["brew", "untap", TAP], env, person.work)


class Files(http.server.ThreadingHTTPServer):
    def handle_error(self, request, client_address):
        """winget asks once for the size and hangs up"""


def winget(diary, person, dist, packaging, version):
    folder = packaging / "winget"
    diary.expect("winget validate", lambda: plain(["winget", "validate", "--manifest", str(folder)], person.env, person.work), 0)
    server = Files(("127.0.0.1", 0), functools.partial(http.server.SimpleHTTPRequestHandler, directory=str(dist)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    local = person.home / "manifest"
    local.mkdir()
    for path in folder.iterdir():
        text = path.read_text(encoding="utf-8")
        text = re.sub(r"https://github\.com/semyonfox/nodget/releases/download/v[^/]+/", f"http://127.0.0.1:{server.server_port}/", text)
        (local / path.name).write_text(text, encoding="utf-8")
    plain(["winget", "settings", "--enable", "LocalManifestFiles"], person.env, person.work)
    diary.expect("winget install", lambda: plain(
        ["winget", "install", "--manifest", str(local), "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"],
        person.env, person.work, 200), 0)
    find = "$env:Path = [Environment]::GetEnvironmentVariable('Path','User') + ';' + [Environment]::GetEnvironmentVariable('Path','Machine') + ';' + $env:LOCALAPPDATA + '\\Microsoft\\WinGet\\Links'; nodget --version"
    diary.expect("the command winget made works", lambda: plain(["powershell", "-NoProfile", "-Command", find], person.env, person.work), 0, version)
    diary.expect("winget uninstall", lambda: plain(["winget", "uninstall", "--manifest", str(local), "--accept-source-agreements", "--disable-interactivity"], person.env, person.work, 200), 0)
    server.shutdown()
