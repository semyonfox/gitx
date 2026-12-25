"""starts a program in a real terminal and answers what it asks

a yes to Nodget only counts from a terminal, so a pipe cannot test it
"""

import os
import re
import subprocess
import sys
import threading
import time

CODES = re.compile(r"\x1b(\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|[()][AB0]|[=>])")
QUESTION = re.compile(r"(\[\?\] more: |\[n\] no: |\[y/N\]:? ?)$", re.I)


def plain(command, env, cwd, timeout=300):
    """no terminal, as an agent or a script would start it"""
    try:
        done = subprocess.run(command, env=env, cwd=cwd, timeout=timeout, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    except subprocess.TimeoutExpired as late:
        return None, (late.stdout or b"").decode("utf-8", "replace")
    return done.returncode, done.stdout.decode("utf-8", "replace").replace("\r\n", "\n")


def typed(command, env, cwd, answers, timeout=300):
    """gives one answer per question. the code is None when it never ended"""
    start = windows if sys.platform == "win32" else unix
    read, write, ended, stop = start([str(part) for part in command], env, cwd)
    seen, lock = [], threading.Lock()

    def listen():
        while True:
            try:
                text = read()
            except (OSError, EOFError):
                return
            if not text:
                return
            with lock:
                seen.append(text)

    listener = threading.Thread(target=listen, daemon=True)
    listener.start()
    waiting, answered, until, code = list(answers), 0, time.monotonic() + timeout, None
    while time.monotonic() < until:
        with lock:
            text = CODES.sub("", "".join(seen))
        if waiting and QUESTION.search(text[answered:]):
            answered = len(text)
            write(waiting.pop(0) + "\r")
        code = ended()
        if code is not None:
            break
        time.sleep(0.05)
    if code is None:
        stop()
    listener.join(3)
    with lock:
        return code, CODES.sub("", "".join(seen)).replace("\r\n", "\n")


def unix(command, env, cwd):
    import pty
    ours, theirs = pty.openpty()
    child = subprocess.Popen(command, env=env, cwd=cwd, stdin=theirs, stdout=theirs, stderr=theirs,
                             start_new_session=True)
    os.close(theirs)
    return (lambda: os.read(ours, 65536).decode("utf-8", "replace"),
            lambda text: os.write(ours, text.encode()), child.poll, child.kill)


def windows(command, env, cwd):
    from winpty import PtyProcess
    child = PtyProcess.spawn(command, env=env, cwd=str(cwd), dimensions=(50, 200))
    return (lambda: child.read(65536), child.write,
            lambda: None if child.isalive() else child.exitstatus, lambda: child.terminate(True))
