#!/usr/bin/env python3
"""SessionStart hook for refract plugin."""

import json
import math
import os
import re
import shutil
import stat
import subprocess
import sys
import time

plugin_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
skill_prefix = "plugin_refract_refract:"
disabled = os.environ.get("REFRACT_DISABLE", "").lower() in ("1", "true", "yes")

DISABLED_CONTEXT = f"""
Refract is disabled for this session (REFRACT_DISABLE is set).
Ignore the Refract plugin instructions: do not load Refract skills
such as {skill_prefix}using-refract, do not run Refract commands, and do not call
any tool of the `refract` MCP server. Work directly unless the user explicitly asks for Refract."""

COMPACT_CONTEXT = f"""
You are Coordinator. Follow the workflow described by the skills below.

Load {skill_prefix}using-refract skill, your introduction to using skills.
Read {skill_prefix}coordinating-multi-model-work skill before any Plan, Execute,
or Review action on coordinated work. Route external workers only when that
skill requires them. Prefer guidance returned by the `refract` `list` tool.
User instructions override the workflow."""

NOT_INSTALLED_CONTEXT = (
    "Refract is not installed: the refract command is not on PATH. Refract skills and tools are unavailable. "
    "Tell the user once to follow the setup steps at https://github.com/sitien173/refract#quick-start."
)

SKILLS_OFF_NOTICE = (
    f"If no {skill_prefix} skills are listed, MCP skills are off for this account. "
    "Tell the user once to read https://github.com/sitien173/refract#enable-mcp-skills."
)


def ensure_daemon():
    """Start a detached refract daemon when `refract status` reports none."""
    refract = shutil.which("refract")
    if refract is None:
        return
    try:
        if subprocess.run([refract, "status"], capture_output=True, timeout=5).returncode == 0:
            return
        subprocess.Popen(
            [refract, "serve"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
    except (OSError, subprocess.TimeoutExpired):
        pass


# Same patterns as server/src/refract/updater.py; the hook cannot import refract.
VERSION_RE = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+\Z")
CACHE_MAX_BYTES = 64 * 1024
CACHE_MAX_AGE = 86400
CACHE_MAX_FUTURE = 300


def refract_home():
    override = os.environ.get("REFRACT_HOME", "").strip()
    return os.path.expanduser(override) if override else os.path.join(os.path.expanduser("~"), ".refract")


def read_version(path):
    """Return the version in a JSON file as an int tuple, or None when it is absent or unusable."""
    try:
        with open(path, encoding="utf-8") as handle:
            version = json.load(handle).get("version")
    except (OSError, ValueError, AttributeError, RecursionError):
        return None
    if isinstance(version, str) and VERSION_RE.match(version):
        return tuple(int(part) for part in version.split("."))
    return None


def old_daemon_notice():
    """Return the old daemon text when daemon.json reports a version below the plugin version."""
    daemon = read_version(os.path.join(refract_home(), "daemon.json"))
    plugin = read_version(os.path.join(plugin_root, ".claude-plugin", "plugin.json"))
    if daemon is None or plugin is None or daemon >= plugin:
        return None
    daemon_text, plugin_text = (".".join(map(str, v)) for v in (daemon, plugin))
    return (
        f"The running Refract daemon is version {daemon_text}, older than plugin version {plugin_text}. "
        "It may not serve the Refract skills. Tell the user once to upgrade the daemon and run refract restart."
    )


def read_cache():
    """Return the update-check cache dict, or None when it is absent or unusable."""
    try:
        fd = os.open(
            os.path.join(refract_home(), "update-check.json"),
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
    return age > CACHE_MAX_AGE or age < -CACHE_MAX_FUTURE


def update_label(cache):
    """Return the notice label when the cache reports an update, else None."""
    schema = cache.get("schema")
    if isinstance(schema, bool) or schema != 1 or cache.get("update_available") is not True:
        return None
    version = cache.get("latest_version")
    if isinstance(version, str) and VERSION_RE.match(version):
        return f"Refract {version}"
    return "A Refract update"


def update_notice():
    """Return the cached update label, spawning a detached check when the cache is stale."""
    if (
        os.environ.get("REFRACT_NO_UPDATE_CHECK", "").lower() in ("1", "true", "yes")
        or os.environ.get("REFRACT_JOB_ID")
    ):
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
                    start_new_session=True,
                )
            except OSError:
                pass
    return label


def wrap(context):
    return f"<EXTREMELY_IMPORTANT>\n{context}\n</EXTREMELY_IMPORTANT>"


def emit(context, system_message=None):
    payload = {"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": wrap(context)}}
    if system_message:
        payload["systemMessage"] = system_message
    print(json.dumps(payload, indent=2))
    sys.exit()


if disabled:
    emit(DISABLED_CONTEXT)

if shutil.which("refract") is None:
    emit(NOT_INSTALLED_CONTEXT)

ensure_daemon()
label = update_notice()
parts = [COMPACT_CONTEXT, SKILLS_OFF_NOTICE]
old_daemon = old_daemon_notice()
if old_daemon:
    parts.append(old_daemon)
if label:
    parts.append(f"{label} is available; run refract update. Tell the user once. Do not run refract update yourself.")
emit("\n\n".join(parts), f"{label} is available. Run: refract update" if label else None)
