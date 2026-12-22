#!/usr/bin/env python3
"""Relay an AskUserQuestion call to the Refract dashboard and Telegram.

The Refract pane module (hooks/pane/ask.ts) runs this script while the terminal dialog is open.
It reads a hook-style event on stdin and prints the answers as PreToolUse hook output.
Any failure ends with exit 0 and no output, so only the terminal dialog answers.
"""

import json
import os
import sys
import time
import urllib.request

HTTP_TIMEOUT = 35


def load_daemon():
    override = os.environ.get("REFRACT_HOME", "").strip()
    home = os.path.expanduser(override) if override else os.path.join(os.path.expanduser("~"), ".refract")
    with open(os.path.join(home, "daemon.json"), encoding="utf-8") as handle:
        data = json.load(handle)
    host, port, token = data["host"], data["port"], data["ask_token"]
    if not isinstance(host, str) or isinstance(port, bool) or not isinstance(port, int) or not isinstance(token, str):
        raise ValueError("bad daemon.json")
    netloc = f"[{host}]:{port}" if ":" in host else f"{host}:{port}"
    return f"http://{netloc}", token


def post(base, token, path, body, timeout):
    request = urllib.request.Request(
        base + path,
        data=json.dumps(body).encode("utf-8"),
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
        method="POST",
    )
    # No proxies: the bearer token goes only to the daemon.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=timeout) as response:
        return json.loads(response.read().decode("utf-8"))


def main():
    if os.environ.get("REFRACT_DISABLE", "").lower() in ("1", "true", "yes") or os.environ.get("REFRACT_JOB_ID"):
        return
    event = json.loads(sys.stdin.buffer.read().decode("utf-8"))
    questions = event["tool_input"]["questions"]
    base, token = load_daemon()
    started = time.monotonic()
    created = post(
        base,
        token,
        "/session-ask",
        {"kind": "question", "session_id": event["session_id"], "cwd": event.get("cwd", ""), "questions": questions},
        HTTP_TIMEOUT,
    )
    ask_id, deadline = created["id"], started + float(created["deadline_s"])
    while time.monotonic() < deadline:
        result = post(base, token, f"/session-ask/{ask_id}/wait", {}, HTTP_TIMEOUT)
        if result["state"] == "open":
            continue
        if result["state"] == "answered" and isinstance(result.get("answers"), dict):
            output = {
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "allow",
                    "updatedInput": {"questions": questions, "answers": result["answers"]},
                }
            }
            sys.stdout.write(json.dumps(output) + "\n")
        return


if __name__ == "__main__":
    try:
        main()
    except BaseException:  # noqa: BLE001 - any failure must leave Claude Code's normal prompt
        pass
    sys.exit(0)
