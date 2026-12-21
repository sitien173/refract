#!/usr/bin/env python3
"""Print the loopback base URL of the local Refract daemon, for the Refract pane transcript reads.

The script reads only `host` and `port` from daemon.json and never prints a token.
It prints nothing when daemon.json is missing or malformed, or when its host is not loopback.
Always exits 0.
"""

import ipaddress
import json
import os
import sys


def loopback(host):
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def main():
    override = os.environ.get("REFRACT_HOME", "").strip()
    home = os.path.expanduser(override) if override else os.path.join(os.path.expanduser("~"), ".refract")
    with open(os.path.join(home, "daemon.json"), encoding="utf-8") as handle:
        data = json.load(handle)
    host, port = data["host"], data["port"]
    if not isinstance(host, str) or not loopback(host):
        return
    if isinstance(port, bool) or not isinstance(port, int) or not 0 < port < 65536:
        return
    netloc = f"[{host}]:{port}" if ":" in host else f"{host}:{port}"
    sys.stdout.write(f"http://{netloc}\n")


if __name__ == "__main__":
    try:
        main()
    except BaseException:  # noqa: BLE001 - any failure leaves the transcript off
        pass
    sys.exit(0)
