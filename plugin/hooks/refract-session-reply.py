#!/usr/bin/env python3
"""Stop hook (asyncRewake): relay a turn-end message to the dashboard and Telegram.

A reply wakes the idle session: the hook writes it to stderr and exits 2. Any other
outcome ends with exit 0 and no output.
"""

import json
import os
import sys
import time
import urllib.request

HTTP_TIMEOUT = 35
SOURCES = {"dashboard": "the dashboard", "telegram": "Telegram"}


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
    """Return the reply line to send to Claude, or None."""
    if os.environ.get("REFRACT_DISABLE", "").lower() in ("1", "true", "yes") or os.environ.get("REFRACT_JOB_ID"):
        return None
    event = json.loads(sys.stdin.buffer.read().decode("utf-8"))
    message = event.get("last_assistant_message")
    # A woken turn can end with a new question, so stop_hook_active does not skip the relay.
    if not isinstance(message, str) or not message.strip():
        return None
    base, token = load_daemon()
    started = time.monotonic()
    body = {"kind": "reply", "session_id": event["session_id"], "cwd": event.get("cwd", ""), "message": message}
    if event.get("prompt_id"):
        body["prompt_id"] = event["prompt_id"]
    channel = os.environ.get("CLAUDE_PLUGIN_OPTION_RELAY_MODE") == "channel"
    if channel:
        body["channel"] = True
    created = post(base, token, "/session-ask", body, HTTP_TIMEOUT)
    if channel:
        return None
    ask_id, deadline = created["id"], started + float(created["deadline_s"])
    while time.monotonic() < deadline:
        result = post(base, token, f"/session-ask/{ask_id}/wait", {}, HTTP_TIMEOUT)
        if result["state"] == "open":
            continue
        reply = result.get("reply")
        if result["state"] == "answered" and isinstance(reply, str) and reply:
            return f"The user replied from {SOURCES.get(result.get('source'), 'the dashboard')}: {reply}"
        return None
    return None


if __name__ == "__main__":
    line = None
    try:
        line = main()
    except BaseException:  # noqa: BLE001 - any failure must leave the session idle
        pass
    if line:
        sys.stderr.buffer.write(line.encode("utf-8") + b"\n")
        sys.stderr.flush()
        sys.exit(2)
    sys.exit(0)
