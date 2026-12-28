#!/usr/bin/env python3
"""SessionStart hook for refract plugin."""

import json
import math
import os
import re
import shutil
import stat
import subprocess
import tempfile
import time

plugin_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
skill_prefix = "refract:"
disabled = os.environ.get("REFRACT_DISABLE", "").lower() in ("1", "true", "yes")
# The daemon check and the memory summary wait at the same time and share this deadline, which stays below the hook
# timeout in hooks.json.
HOOK_WAIT_S = 5

DISABLED_CONTEXT = f"""Refract is disabled for this session (REFRACT_DISABLE is set).
Ignore the Refract plugin instructions: do not load Refract skills
such as {skill_prefix}using-refract, do not run Refract commands, and do not call
any tool of the `refract` MCP server. Work directly unless the user explicitly asks for Refract."""

CONTEXT = f"""You are Coordinator.

Do a task directly, with no board and no checkpoint, only when the user asks for direct work,
or when the task stays in one component, needs no design decision, and has no security, data-loss,
migration, concurrency, or public-interface risk. Then run `{skill_prefix}verifying-before-completion`.
All other work runs the full gate: load `{skill_prefix}coordinating-work`.
Before you finish a work thread, record each preference that the user confirmed in it with `{skill_prefix}remember`.

Load {skill_prefix}using-refract for the routing rules. Choose agents and profiles that the `refract` `list` tool returns.
User instructions override the workflow.

Bundled worker contracts:
- {os.path.join(plugin_root, "shared", "worker-contract.md")}
- {os.path.join(plugin_root, "shared", "erp.md")}
- {os.path.join(plugin_root, "shared", "notes-template.md")}"""


# Same flags as the detached processes of server-rs/crates/refract/src/runner/processes.rs. A process with no
# console would open a window for each console program that it starts.
def detached_kwargs():
    """Return Popen options for a detached process."""
    if os.name == "nt":
        return {
            "creationflags": (
                getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
                | getattr(subprocess, "CREATE_NO_WINDOW", 0)
            ),
        }
    return {"start_new_session": True}


def ensure_daemon(deadline):
    """Start a detached refract daemon when `refract status` reports none."""
    refract = shutil.which("refract")
    if refract is None:
        return
    try:
        status = subprocess.run(
            [refract, "status"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=max(0, deadline - time.monotonic()),
        )
        if status.returncode == 0:
            return
        subprocess.Popen(
            [refract, "serve"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            **detached_kwargs(),
        )
    except (OSError, subprocess.TimeoutExpired):
        pass


# Same cache rules as server-rs/crates/refract/src/updater.rs.
VERSION_RE = re.compile(r"[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}\Z")
CACHE_MAX_BYTES = 64 * 1024
CACHE_MAX_AGE = 86400


def read_cache():
    """Return the update-check cache dict, or None when it is absent or unusable."""
    override = os.environ.get("REFRACT_HOME", "").strip()
    home = os.path.expanduser(override) if override else os.path.join(os.path.expanduser("~"), ".refract")
    try:
        fd = os.open(
            os.path.join(home, "update-check.json"),
            os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0),
        )
        try:
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                return None
            raw = os.read(fd, CACHE_MAX_BYTES + 1)
        finally:
            os.close(fd)
        if len(raw) > CACHE_MAX_BYTES:
            return None
        data = json.loads(raw.decode("utf-8"))
    except (OSError, ValueError, RecursionError):
        return None
    return data if isinstance(data, dict) else None


def is_stale(cache):
    if cache is None:
        return True
    checked_at = cache.get("checked_at")
    if isinstance(checked_at, bool) or not isinstance(checked_at, (int, float)) or not math.isfinite(checked_at):
        return True
    age = time.time() - checked_at
    return not 0 <= age < CACHE_MAX_AGE


def update_label(cache):
    """Return the notice label when the cache reports an update, else None."""
    schema = cache.get("schema")
    if type(schema) is not int or schema != 1 or cache.get("update_available") is not True:
        return None
    version = cache.get("latest_version")
    if isinstance(version, str) and VERSION_RE.match(version):
        return f"Refract {version}"
    return "A Refract update"


def update_notice():
    """Return the cached update label, spawning a detached check when the cache is stale."""
    if os.environ.get("REFRACT_NO_UPDATE_CHECK", "").lower() in ("1", "true", "yes"):
        return None
    cache = read_cache()
    try:
        stale = is_stale(cache)
        label = update_label(cache) if cache is not None else None
    except Exception:
        # Cache contents the checks cannot handle, such as an int too large for a float.
        stale, label = True, None
    if stale:
        refract = shutil.which("refract")
        if refract is not None:
            try:
                subprocess.Popen(
                    [refract, "update", "--check"],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    **detached_kwargs(),
                )
            except OSError:
                pass
    return label


def start_memory_summary():
    """Start the memory summary of the current directory. Return the process and its output file, or None."""
    refract = shutil.which("refract")
    if refract is None:
        return None
    try:
        # A file, not a pipe: a child of the command that outlives the deadline cannot keep the hook waiting.
        output = tempfile.TemporaryFile()
        process = subprocess.Popen(
            [refract, "memory", "summary", "--max-bytes", "3000"],
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.DEVNULL,
        )
    except OSError:
        return None
    return process, output


def memory_context(started, deadline):
    """Return the summary that `start_memory_summary` asked for, or None when there is none by the deadline."""
    if started is None:
        return None
    process, output = started
    with output:
        try:
            # An older binary has no memory command and exits non-zero.
            if process.wait(timeout=max(0, deadline - time.monotonic())) != 0:
                return None
            output.seek(0)
            text = output.read().decode("utf-8", "replace").rstrip()
        except subprocess.TimeoutExpired:
            # No wait after the kill: the hook does not block on a process that is slow to end. The kill reaches only
            # this process. A git process that it started can run on, and it cannot hold the hook, because the output
            # goes to a file.
            process.kill()
            return None
        except OSError:
            return None
    return text or None


def emit(context, message=None):
    payload = {"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": context}}
    if message:
        payload["systemMessage"] = message
    print(json.dumps(payload, indent=2))


def main():
    # A worker session gets its instructions from its job: no output and no daemon start.
    if os.environ.get("REFRACT_JOB_ID"):
        return
    if disabled:
        emit(DISABLED_CONTEXT)
        return
    label = None
    deadline = time.monotonic() + HOOK_WAIT_S
    summary = start_memory_summary()
    try:
        ensure_daemon(deadline)
        label = update_notice()
    except Exception:
        # The session starts also when the daemon or the update check fails.
        pass
    context = CONTEXT
    memory = memory_context(summary, deadline)
    if memory is not None:
        context = f"{context}\n\n{memory}"
    if label is None:
        emit(context)
        return
    notice = f"{label} is available; run refract update. Tell the user once. Do not run refract update yourself."
    emit(f"{context}\n\n{notice}", f"{label} is available. Run: refract update")


main()
