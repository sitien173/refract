"""Stdlib `refract ask` and `refract update-steps` for workers on a remote host; mirrors `refract.cli`.

The supervisor copies this file into the attempt's run folder and puts a `refract` launcher for it on PATH.
"""

import json
import os
import sys
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit, urlunsplit
from urllib.request import Request, urlopen

DEFAULT_ASK_TIMEOUT_S = 300
_STEPS_TIMEOUT_S = 10


def _ask(question):
    url = os.environ.get("REFRACT_ASK_URL")
    token = os.environ.get("REFRACT_ASK_TOKEN")
    if not url or not token:
        sys.stderr.write("refract ask requires REFRACT_ASK_URL and REFRACT_ASK_TOKEN.\n")
        return 1
    if not question.strip():
        sys.stderr.write("Question must not be empty.\n")
        return 1
    try:
        timeout_s = int(os.environ.get("REFRACT_ASK_TIMEOUT_S", DEFAULT_ASK_TIMEOUT_S)) + 10
        request = Request(
            url,
            data=json.dumps({"token": token, "question": question}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urlopen(request, timeout=timeout_s) as response:
            answer = json.load(response)["answer"]
        if not isinstance(answer, str):
            raise TypeError("Invalid answer")
    except HTTPError as exc:
        sys.stderr.write(f"Coordinator rejected the question: HTTP {exc.code}.\n")
        return 1
    except (OSError, URLError):
        sys.stderr.write("Coordinator connection failed.\n")
        return 1
    except (ValueError, KeyError, TypeError):
        sys.stderr.write("Coordinator response or ask environment is invalid.\n")
        return 1
    sys.stdout.write(answer + "\n")
    return 0


def _steps_url(ask_url):
    parts = urlsplit(ask_url)
    if parts.scheme not in {"http", "https"} or not parts.netloc:
        raise ValueError("Invalid REFRACT_ASK_URL")
    path = parts.path.rstrip("/")
    new_path = path[: -len("/ask")] + "/steps" if path.endswith("/ask") else "/steps"
    return urlunsplit((parts.scheme, parts.netloc, new_path, "", ""))


def _update_steps():
    ask_url = os.environ.get("REFRACT_ASK_URL")
    token = os.environ.get("REFRACT_ASK_TOKEN")
    if not ask_url or not token:
        sys.stderr.write("refract update-steps requires REFRACT_ASK_URL and REFRACT_ASK_TOKEN.\n")
        return 1
    try:
        url = _steps_url(ask_url)
    except ValueError:
        sys.stderr.write("REFRACT_ASK_URL is invalid.\n")
        return 1
    try:
        raw = sys.stdin.buffer.read()
        payload = json.loads(raw.decode("utf-8"))
    except (OSError, UnicodeDecodeError, ValueError):
        sys.stderr.write("Standard input must be valid UTF-8 JSON.\n")
        return 1
    if not isinstance(payload, dict) or "steps" not in payload:
        sys.stderr.write("Standard input must be a JSON object with a 'steps' key.\n")
        return 1
    try:
        request = Request(
            url,
            data=json.dumps({"token": token, "steps": payload["steps"]}, ensure_ascii=False).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urlopen(request, timeout=_STEPS_TIMEOUT_S) as response:
            response.read()
    except HTTPError as exc:
        try:
            detail = json.loads(exc.read().decode("utf-8", errors="replace")).get("error")
        except (ValueError, AttributeError):
            detail = None
        message = detail if isinstance(detail, str) and detail else f"HTTP {exc.code}"
        if token in message:
            message = f"HTTP {exc.code}"
        sys.stderr.write(f"Failed to update steps: {message}\n")
        return 1
    except (OSError, URLError):
        sys.stderr.write("Coordinator connection failed.\n")
        return 1
    return 0


def main(argv):
    if len(argv) == 2 and argv[0] == "ask":
        return _ask(argv[1])
    if argv == ["update-steps"]:
        return _update_steps()
    sys.stderr.write("usage: refract ask QUESTION | refract update-steps\n")
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
