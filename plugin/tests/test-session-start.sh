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

# A fake refract logs each call, so no test can reach a real daemon.
fake = bin_dir / "fake_refract.py"
fake.write_text(
    "import os, sys, time\n"
    "with open(os.environ['REFRACT_STUB_LOG'], 'a') as log:\n"
    "    log.write(' '.join(sys.argv[1:]) + '\\n')\n"
    "if sys.argv[1] == 'update':\n"
    "    time.sleep(float(os.environ.get('REFRACT_STUB_UPDATE_SLEEP', '0')))\n"
    "if sys.argv[1] == 'status':\n"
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
    log.write_text("")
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


def calls(*expected):
    """Wait for the expected calls, then check that no other call follows."""
    for _ in range(100):
        if len(log.read_text().splitlines()) >= len(expected):
            break
        time.sleep(0.05)
    time.sleep(0.5)
    assert sorted(log.read_text().splitlines()) == sorted(expected), (log.read_text(), expected)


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

# The subprocess waits of the hook stay below its hooks.json timeout.
entry = json.loads((root / "hooks" / "hooks.json").read_text())["hooks"]["SessionStart"][0]
assert entry["matcher"] == "startup|resume|clear|compact"
source_text = (root / "hooks" / "refract-session-start.py").read_text()
assert source_text.count("timeout=") == 1 and "timeout=STATUS_TIMEOUT_S" in source_text
assert "STATUS_TIMEOUT_S = 5\n" in source_text and entry["hooks"][0]["timeout"] > 5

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
