#!/usr/bin/env python3
"""UserPromptSubmit hook: close open session asks when the user types in the terminal.

Always exits 0 with no output, in under 2 seconds.
"""

import json
import os
import sys
import urllib.request

HTTP_TIMEOUT = 1.0


def main():
    if os.environ.get("REFRACT_DISABLE", "").lower() in ("1", "true", "yes") or os.environ.get("REFRACT_JOB_ID"):
        return
    event = json.loads(sys.stdin.buffer.read().decode("utf-8"))
    body = {"session_id": event["session_id"]}
    # Every prompt starts a new turn, whose own Stop hook creates a new reply request. The
    # prompt_id lets the daemon close a reply request of an older turn that arrives after this call.
    if event.get("prompt_id"):
        body["prompt_id"] = event["prompt_id"]
    override = os.environ.get("REFRACT_HOME", "").strip()
    home = os.path.expanduser(override) if override else os.path.join(os.path.expanduser("~"), ".refract")
    with open(os.path.join(home, "daemon.json"), encoding="utf-8") as handle:
        data = json.load(handle)
    host, port, token = data["host"], data["port"], data["ask_token"]
    if not isinstance(host, str) or isinstance(port, bool) or not isinstance(port, int) or not isinstance(token, str):
        return
    netloc = f"[{host}]:{port}" if ":" in host else f"{host}:{port}"
    request = urllib.request.Request(
        f"http://{netloc}/session-ask/close",
        data=json.dumps(body).encode("utf-8"),
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
        method="POST",
    )
    # No proxies: the bearer token goes only to the daemon.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=HTTP_TIMEOUT) as response:
        response.read()


if __name__ == "__main__":
    try:
        main()
    except BaseException:  # noqa: BLE001 - any failure must not block the prompt
        pass
    sys.exit(0)
