#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
py=python3
"$py" --version >/dev/null 2>&1 || py=python

# The cases run in Python, so they behave the same in Git Bash, on Linux, and on macOS.
"$py" - "$repo_root" <<'PY'
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

root = Path(sys.argv[1]).resolve()
WINDOWS = os.name == "nt"
tmp = Path(tempfile.mkdtemp())
bin_dir, home, log = tmp / "bin", tmp / "refract-home", tmp / "calls"
bin_dir.mkdir()
home.mkdir()
log.mkdir()

# A fake refract logs each call, so no test can reach a real daemon.
fake = bin_dir / "fake_refract.py"
fake.write_text(
    "import os, sys, time\n"
    # One file for each call: processes that append to one file can overwrite each other on Windows.
    "with open(os.path.join(os.environ['REFRACT_STUB_LOG'], str(os.getpid())), 'w') as log:\n"
    "    log.write(' '.join(sys.argv[1:]))\n"
    "if sys.argv[1] == 'update':\n"
    "    time.sleep(float(os.environ.get('REFRACT_STUB_UPDATE_SLEEP', '0')))\n"
    "if sys.argv[1] == 'memory':\n"
    "    time.sleep(float(os.environ.get('REFRACT_STUB_MEMORY_SLEEP', '0')))\n"
    "    block = os.environ.get('REFRACT_STUB_MEMORY_FILE')\n"
    "    if block:\n"
    "        with open(block, 'rb') as data:\n"
    "            sys.stdout.buffer.write(data.read())\n"
    "    sys.exit(int(os.environ.get('REFRACT_STUB_MEMORY_EXIT', '0')))\n"
    "if sys.argv[1] == 'status':\n"
    "    time.sleep(float(os.environ.get('REFRACT_STUB_STATUS_SLEEP', '0')))\n"
    "    sys.exit(int(os.environ.get('REFRACT_STUB_STATUS', '0')))\n"
)
if WINDOWS:
    (bin_dir / "refract.cmd").write_text(f'@"{sys.executable}" "%~dp0fake_refract.py" %*\n')
else:
    stub = bin_dir / "refract"
    stub.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{fake}" "$@"\n')
    stub.chmod(0o755)

# Drop every directory that holds a real refract, and every inherited REFRACT_ variable.
names = ("refract", "refract.exe", "refract.cmd", "refract.bat")
safe_path = [
    entry for entry in os.environ["PATH"].split(os.pathsep)
    if entry and not any(os.path.exists(os.path.join(entry, name)) for name in names)
]
base_env = {key: value for key, value in os.environ.items() if not key.upper().startswith("REFRACT_")}
base_env.pop("Path", None)
base_env.update(
    PATH=os.pathsep.join([str(bin_dir), *safe_path]),
    HOME=str(tmp / "user"),
    USERPROFILE=str(tmp / "user"),
    REFRACT_HOME=str(home),
    REFRACT_STUB_LOG=str(log),
)
assert Path(shutil.which("refract", path=base_env["PATH"])).parent == bin_dir


def seed(age=0.0, available=False, version=None, directory=home, raw=None):
    directory.mkdir(parents=True, exist_ok=True)
    cache = {"schema": 1, "checked_at": time.time() - age, "update_available": available, "latest_version": version}
    (directory / "update-check.json").write_bytes(json.dumps(cache).encode() if raw is None else raw)


def run(source="startup", plugin=root, **env):
    for entry in log.iterdir():
        entry.unlink()
    done = subprocess.run(
        [sys.executable, str(plugin / "hooks" / "refract-session-start.py")],
        input=json.dumps({"hook_event_name": "SessionStart", "source": source}),
        env={**base_env, **env},
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert done.returncode == 0, done.stderr
    return json.loads(done.stdout) if done.stdout.strip() else None


MEMORY = "memory summary --max-bytes 3000"


def calls(*expected):
    """Wait for the expected calls, then check that no other call follows."""
    # Every run that looks for the daemon also asks for the memory summary.
    if "status" in expected:
        expected += (MEMORY,)
    for _ in range(100):
        if len(list(log.iterdir())) >= len(expected):
            break
        time.sleep(0.05)
    time.sleep(0.5)
    made = sorted(entry.read_text() for entry in log.iterdir())
    assert made == sorted(expected), (made, expected)


def context(payload, plugin=root):
    specific = payload["hookSpecificOutput"]
    assert specific["hookEventName"] == "SessionStart"
    text = specific["additionalContext"]
    for needle in (
        "You are Coordinator.",
        "Do a task directly, with no board and no checkpoint,",
        "load `refract:coordinating-work`",
        "the `refract` `list` tool",
        str(plugin / "shared" / "worker-contract.md"),
        str(plugin / "shared" / "erp.md"),
        str(plugin / "shared" / "notes-template.md"),
    ):
        assert needle in text, needle
    for banned in ("EXTREMELY_IMPORTANT", "journal", "mcp__"):
        assert banned not in text, banned
    return text


seed()

# Every matcher source gives the context and leaves a running daemon alone.
for source in ("startup", "resume", "clear", "compact"):
    payload = run(source)
    context(payload)
    assert "systemMessage" not in payload
    calls("status")

# A plugin root with spaces, and a PATH without refract.
spaced = tmp / "plugin root"
shutil.copytree(root / "hooks", spaced / "hooks", ignore=shutil.ignore_patterns("pane", "__pycache__"))
context(run(plugin=spaced), plugin=spaced)
context(run(PATH=os.pathsep.join(safe_path)))
calls()

# Daemon down: the hook starts it in the background.
context(run(REFRACT_STUB_STATUS="1"))
calls("status", "serve")

# Disabled: only the short text, with no daemon start and no update check.
seed(age=100000, available=True, version="9.9.9")
for value in ("1", "TRUE", "yes"):
    payload = run(REFRACT_DISABLE=value, REFRACT_STUB_STATUS="1")
    text = payload["hookSpecificOutput"]["additionalContext"]
    assert "Refract is disabled for this session" in text
    assert "Coordinator" not in text and "systemMessage" not in payload
    calls()

# Worker session: no output, no daemon start, also when disabled.
for extra in ({}, {"REFRACT_DISABLE": "1"}):
    assert run(REFRACT_JOB_ID="job-1", REFRACT_STUB_STATUS="1", **extra) is None
    calls()

# A fresh cache with an update gives the notice.
notice = "is available; run refract update. Tell the user once. Do not run refract update yourself."
for version, label in (("2.6.0", "Refract 2.6.0"), (None, "A Refract update"), ("2.6", "A Refract update"),
                       ("2.6.0;rm -rf /", "A Refract update"), ("2.6.0\n", "A Refract update")):
    seed(age=10, available=True, version=version)
    payload = run()
    assert context(payload).endswith(f"{label} {notice}"), payload
    assert payload["systemMessage"] == f"{label} is available. Run: refract update"
    assert "rm -rf" not in json.dumps(payload)
    calls("status")

# Opt-out: no notice and no check, also with a stale cache.
seed(age=100000, available=True, version="2.6.0")
assert "systemMessage" not in run(REFRACT_NO_UPDATE_CHECK="Yes")
calls("status")

# A stale, future, missing, or unusable cache starts a detached check.
for case in (
    {"age": 90000},
    {"age": -60},
    {"raw": b"{not json"},
    {"raw": b"\xff\xfe"},
    {"raw": b"[1]"},
    {"raw": b"[" * 100000},
    {"raw": b" " * 70000 + b"{}"},
    {"raw": b'{"schema": 1, "checked_at": true}'},
    {"raw": b'{"schema": 1, "checked_at": 1' + b"0" * 400 + b"}"},
):
    seed(**case)
    context(run())
    calls("status", "update --check")
(home / "update-check.json").unlink()
context(run())
calls("status", "update --check")

# A stale cache that reports an update still gives the notice, and checks again.
seed(age=100000, available=True, version="2.6.0")
assert run()["systemMessage"] == "Refract 2.6.0 is available. Run: refract update"
calls("status", "update --check")

# Another schema gives no notice.
for schema in (b"true", b"1.0", b"2"):
    seed(raw=b'{"schema": ' + schema + b', "checked_at": %d, "update_available": true}' % int(time.time()))
    assert "systemMessage" not in run()
    calls("status")

# REFRACT_HOME is stripped and expanded.
seed(age=10, available=True, version="2.6.0", directory=tmp / "user" / "notice-home")
assert run(REFRACT_HOME=" ~/notice-home ")["systemMessage"].startswith("Refract 2.6.0 ")

# The check is detached: the hook returns while it still runs.
seed(age=100000)
start = time.monotonic()
run(REFRACT_STUB_UPDATE_SLEEP="5")
assert time.monotonic() - start < 4
calls("status", "update --check")

# A link or a FIFO at the cache path is never read, where the system has them.
if not WINDOWS:
    seed(age=10, available=True, version="2.6.0", directory=tmp / "real-cache")
    target = home / "update-check.json"
    target.unlink()
    target.symlink_to(tmp / "real-cache" / "update-check.json")
    assert "systemMessage" not in run()
    target.unlink()
    os.mkfifo(target)
    assert "systemMessage" not in run()
    # A later seed() that opens the FIFO to write would wait for a reader for ever.
    target.unlink()

# Memory: a binary that is absent, too old, or has nothing to say leaves the plain context.
seed()
plain = context(run())
block_file = tmp / "memory-block"


def with_block(data, **env):
    block_file.write_bytes(data)
    return context(run(REFRACT_STUB_MEMORY_FILE=str(block_file), **env))


assert context(run(PATH=os.pathsep.join(safe_path))) == plain
calls()
assert with_block(b"error: unrecognized subcommand", REFRACT_STUB_MEMORY_EXIT="2") == plain
assert with_block(b"") == plain
assert with_block(b" \n") == plain
assert "`refract:remember`" in plain

# A block follows the context, decoded as UTF-8 also with a bad byte, up to the byte limit of the command.
accented = "Caf" + chr(0xE9) + " "
head = ("Remembered about this user.\nM-0001: " + accented).encode("utf-8") + b"\xff\n"
full = head + b"x" * (3000 - len(head))
assert len(full) == 3000
text = with_block(full)
assert text == f"{plain}\n\n{full.decode('utf-8', 'replace')}", ascii(text[len(plain):][:200])
assert accented + chr(0xFFFD) in text and len(text) < 10000
calls("status")

# The update notice stays last.
seed(age=10, available=True, version="2.6.0")
assert with_block(b"M-0001: kept\n").endswith(f"M-0001: kept\n\nRefract 2.6.0 {notice}")
seed()

# A slow summary is dropped within the hook timeout.
start = time.monotonic()
assert with_block(b"M-0001: late\n", REFRACT_STUB_MEMORY_SLEEP="12") == plain
assert time.monotonic() - start < 8

# The status check and the summary wait at the same time, and they share one deadline of 5 seconds.
start = time.monotonic()
assert with_block(b"M-0001: late\n", REFRACT_STUB_MEMORY_SLEEP="12", REFRACT_STUB_STATUS_SLEEP="12") == plain
assert time.monotonic() - start < 7, time.monotonic() - start
start = time.monotonic()
assert with_block(b"M-0001: both\n", REFRACT_STUB_MEMORY_SLEEP="4", REFRACT_STUB_STATUS_SLEEP="4").endswith(
    "M-0001: both"
)
assert time.monotonic() - start < 7, time.monotonic() - start

# A worker session gets no memory.
block_file.write_bytes(b"M-0001: secret\n")
assert run(REFRACT_JOB_ID="job-1", REFRACT_STUB_MEMORY_FILE=str(block_file)) is None
calls()

# The subprocess waits of the hook stay below its hooks.json timeout.
entry = json.loads((root / "hooks" / "hooks.json").read_text())["hooks"]["SessionStart"][0]
assert entry["matcher"] == "startup|resume|clear|compact"
source_text = (root / "hooks" / "refract-session-start.py").read_text()
assert "HOOK_WAIT_S = 5\n" in source_text
assert entry["hooks"][0]["timeout"] > 5

# The hooks.json command runs the script.
bash = shutil.which("bash")
done = subprocess.run(
    [bash, "-c", entry["hooks"][0]["command"]],
    env={**base_env, "CLAUDE_PLUGIN_ROOT": root.as_posix()},
    input="{}", capture_output=True, text=True, timeout=30,
)
assert done.returncode == 0, done.stderr
context(json.loads(done.stdout))

shutil.rmtree(tmp, ignore_errors=True)
print("session-start tests passed")
PY
