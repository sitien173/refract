"""Behavior tests for the Claude Code session question hooks, run against a fake loopback daemon."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Iterator
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

HOOKS = Path(__file__).resolve().parents[2] / "plugin" / "hooks"
TOKEN = "test-ask-token-123"
QUESTIONS = [
    {
        "question": "Which color?",
        "header": "Color",
        "options": [{"label": "Red", "description": "r"}, {"label": "Blue", "description": "b"}],
        "multiSelect": False,
    }
]


@dataclass
class Fake:
    """A scripted daemon: `responses` maps a path suffix to (status, body, delay_s)."""

    port: int
    responses: dict[str, tuple[int, dict[str, Any], float]] = field(default_factory=dict)
    requests: list[dict[str, Any]] = field(default_factory=list)
    release: threading.Event = field(default_factory=threading.Event)

    def reply(self, key: str, body: dict[str, Any], status: int = 200, delay: float = 0.0) -> None:
        self.responses[key] = (status, body, delay)


def _handler(fake: Fake) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args: object) -> None:
            return

        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length") or 0)
            raw = self.rfile.read(length) if length else b""
            fake.requests.append(
                {
                    "path": self.path,
                    "auth": self.headers.get("Authorization"),
                    "body": json.loads(raw) if raw else None,
                }
            )
            key = "wait" if self.path.endswith("/wait") else self.path
            status, body, delay = fake.responses.get(key, (404, {}, 0.0))
            if delay:
                fake.release.wait(delay)
            payload = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            try:
                self.wfile.write(payload)
            except OSError:
                pass

    return Handler


@pytest.fixture
def fake() -> Iterator[Fake]:
    holder = Fake(port=0)
    server = ThreadingHTTPServer(("127.0.0.1", 0), _handler(holder))
    server.daemon_threads = True
    holder.port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield holder
    holder.release.set()
    server.shutdown()
    server.server_close()


@pytest.fixture
def home(tmp_path: Path) -> Path:
    path = tmp_path / "refract-home"
    path.mkdir()
    return path


def write_daemon(home: Path, port: int, token: str = TOKEN) -> None:
    (home / "daemon.json").write_text(
        json.dumps({"host": "127.0.0.1", "port": port, "ask_token": token}), encoding="utf-8"
    )


_TIMED_HOOK_HARNESS = (
    "import json, os, pathlib, runpy, sys, time, urllib.request\n"
    "script, timing_path = sys.argv[1], sys.argv[2]\n"
    "sys.argv = [script]\n"
    "started = time.monotonic()\n"
    "try:\n"
    "    runpy.run_path(script, run_name='__main__')\n"
    "finally:\n"
    "    pathlib.Path(timing_path).write_text(str(time.monotonic() - started), encoding='utf-8')\n"
)


def run_hook(
    script: str, stdin: dict[str, Any], home: Path, **env: str
) -> subprocess.CompletedProcess[bytes]:
    full = {k: v for k, v in os.environ.items() if not k.startswith(("REFRACT_", "HTTP_PROXY", "http_proxy"))}
    full["REFRACT_HOME"] = str(home)
    full.update(env)
    return subprocess.run(
        [sys.executable, str(HOOKS / script), ], input=json.dumps(stdin).encode("utf-8"),
        capture_output=True, env=full, timeout=60, check=False,
    )


def run_hook_timed(
    script: str, stdin: dict[str, Any], home: Path, **env: str
) -> tuple[subprocess.CompletedProcess[bytes], float]:
    """Run a hook after Python startup and stdlib imports; return (result, hook_elapsed_s)."""
    full = {k: v for k, v in os.environ.items() if not k.startswith(("REFRACT_", "HTTP_PROXY", "http_proxy"))}
    full["REFRACT_HOME"] = str(home)
    full.update(env)
    with tempfile.TemporaryDirectory() as td:
        timing_path = Path(td) / "elapsed.txt"
        result = subprocess.run(
            [sys.executable, "-c", _TIMED_HOOK_HARNESS, str(HOOKS / script), str(timing_path)],
            input=json.dumps(stdin).encode("utf-8"),
            capture_output=True,
            env=full,
            timeout=60,
            check=False,
        )
        elapsed = float(timing_path.read_text(encoding="utf-8"))
    return result, elapsed


def ask_stdin() -> dict[str, Any]:
    return {
        "session_id": "s1",
        "cwd": "/work",
        "tool_name": "AskUserQuestion",
        "tool_input": {"questions": QUESTIONS},
    }


def stop_stdin(message: str = "Shall I continue?", active: bool = False) -> dict[str, Any]:
    return {"session_id": "s1", "cwd": "/work", "stop_hook_active": active, "last_assistant_message": message}


def assert_silent(result: subprocess.CompletedProcess[bytes]) -> None:
    assert result.returncode == 0
    assert result.stdout == b""
    assert TOKEN.encode() not in result.stderr


def ask_server(fake: Fake, wait_body: dict[str, Any] | None = None, deadline_s: int = 60) -> None:
    fake.reply("/session-ask", {"id": "a1", "deadline_s": deadline_s})
    fake.reply("wait", wait_body or {"state": "open", "answers": None, "reply": None, "source": None})


# ask-question


def test_question_answered_prints_pretooluse_allow(fake: Fake, home: Path) -> None:
    ask_server(fake, {"state": "answered", "answers": {"Which color?": "Caf\u00e9 Red"}, "reply": None, "source": "telegram"})
    write_daemon(home, fake.port)
    result = run_hook("refract-ask-question.py", ask_stdin(), home)
    assert result.returncode == 0
    assert result.stdout.isascii()
    assert b"\\u00e9" in result.stdout
    assert json.loads(result.stdout) == {
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "allow",
            "updatedInput": {"questions": QUESTIONS, "answers": {"Which color?": "Caf\u00e9 Red"}},
        }
    }
    create = fake.requests[0]
    assert create["path"] == "/session-ask"
    assert create["auth"] == f"Bearer {TOKEN}"
    assert create["body"] == {"kind": "question", "session_id": "s1", "cwd": "/work", "questions": QUESTIONS}
    assert fake.requests[1]["path"] == "/session-ask/a1/wait"
    assert TOKEN.encode() not in result.stdout + result.stderr


def test_question_keeps_waiting_while_open_then_prints_answer(fake: Fake, home: Path) -> None:
    ask_server(fake)
    write_daemon(home, fake.port)

    def flip() -> None:
        while sum(r["path"].endswith("/wait") for r in fake.requests) < 2:
            time.sleep(0.02)
        fake.reply("wait", {"state": "answered", "answers": {"Which color?": "Blue"}, "reply": None, "source": "dashboard"})

    threading.Thread(target=flip, daemon=True).start()
    result = run_hook("refract-ask-question.py", ask_stdin(), home)
    assert json.loads(result.stdout)["hookSpecificOutput"]["updatedInput"]["answers"] == {"Which color?": "Blue"}


def test_question_closed_is_silent(fake: Fake, home: Path) -> None:
    ask_server(fake, {"state": "closed", "answers": None, "reply": None, "source": None})
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-ask-question.py", ask_stdin(), home))


def test_question_stops_at_deadline(fake: Fake, home: Path) -> None:
    ask_server(fake, deadline_s=1)
    fake.responses["wait"] = (200, {"state": "open", "answers": None, "reply": None, "source": None}, 0.1)
    write_daemon(home, fake.port)
    result, elapsed = run_hook_timed("refract-ask-question.py", ask_stdin(), home)
    assert_silent(result)
    assert elapsed < 20


def test_question_daemon_down_is_silent(fake: Fake, home: Path) -> None:
    write_daemon(home, 9)
    assert_silent(run_hook("refract-ask-question.py", ask_stdin(), home))


def test_question_missing_daemon_json_is_silent(home: Path) -> None:
    assert_silent(run_hook("refract-ask-question.py", ask_stdin(), home))


def test_question_wrong_token_is_silent(fake: Fake, home: Path) -> None:
    fake.reply("/session-ask", {"error": "Unauthorized"}, status=401)
    write_daemon(home, fake.port)
    result = run_hook("refract-ask-question.py", ask_stdin(), home)
    assert_silent(result)
    assert len(fake.requests) == 1


def test_question_wait_error_is_silent(fake: Fake, home: Path) -> None:
    fake.reply("/session-ask", {"id": "a1", "deadline_s": 60})
    fake.reply("wait", {"error": "gone"}, status=404)
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-ask-question.py", ask_stdin(), home))


def test_question_bad_stdin_is_silent(home: Path) -> None:
    result = subprocess.run(
        [sys.executable, str(HOOKS / "refract-ask-question.py")], input=b"not json",
        capture_output=True, env={**os.environ, "REFRACT_HOME": str(home)}, timeout=30, check=False,
    )
    assert_silent(result)


@pytest.mark.parametrize("name", ["refract-ask-question.py", "refract-session-reply.py", "refract-session-input.py"])
@pytest.mark.parametrize("env", [{"REFRACT_DISABLE": "YES"}, {"REFRACT_DISABLE": "1"}, {"REFRACT_DISABLE": "true"}, {"REFRACT_JOB_ID": "j1"}])
def test_skip_variables_send_no_request(fake: Fake, home: Path, name: str, env: dict[str, str]) -> None:
    ask_server(fake, {"state": "answered", "answers": {"Which color?": "Red"}, "reply": "x", "source": "dashboard"})
    fake.reply("/session-ask/close", {"closed": 1})
    write_daemon(home, fake.port)
    stdin = ask_stdin() | stop_stdin() | {"prompt": "hi"}
    assert_silent(run_hook(name, stdin, home, **env))
    assert fake.requests == []


# session-reply


@pytest.mark.parametrize(("source", "label"), [("dashboard", "the dashboard"), ("telegram", "Telegram")])
def test_reply_wakes_with_text_on_stderr_and_exit_2(fake: Fake, home: Path, source: str, label: str) -> None:
    ask_server(fake, {"state": "answered", "answers": None, "reply": "go ahead", "source": source})
    write_daemon(home, fake.port)
    result = run_hook("refract-session-reply.py", stop_stdin(), home)
    assert result.returncode == 2
    assert result.stdout == b""
    assert result.stderr.decode("utf-8").strip() == f"The user replied from {label}: go ahead"
    assert fake.requests[0]["body"] == {
        "kind": "reply", "session_id": "s1", "cwd": "/work", "message": "Shall I continue?",
    }
    assert TOKEN.encode() not in result.stderr


def test_reply_sends_the_prompt_id(fake: Fake, home: Path) -> None:
    ask_server(fake, {"state": "closed", "answers": None, "reply": None, "source": None})
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-session-reply.py", {**stop_stdin(), "prompt_id": "p-1"}, home))
    assert fake.requests[0]["body"] == {
        "kind": "reply", "session_id": "s1", "cwd": "/work", "message": "Shall I continue?", "prompt_id": "p-1",
    }


def test_reply_relays_when_stop_hook_active(fake: Fake, home: Path) -> None:
    ask_server(fake, {"state": "answered", "answers": None, "reply": "yes", "source": "telegram"})
    write_daemon(home, fake.port)
    result = run_hook("refract-session-reply.py", stop_stdin(active=True), home)
    assert result.returncode == 2
    assert fake.requests[0]["path"] == "/session-ask"


def test_reply_closed_by_terminal_input_is_silent(fake: Fake, home: Path) -> None:
    ask_server(fake, {"state": "closed", "answers": None, "reply": None, "source": None})
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-session-reply.py", stop_stdin(), home))


def test_reply_expired_is_silent(fake: Fake, home: Path) -> None:
    ask_server(fake, {"state": "expired", "answers": None, "reply": None, "source": None})
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-session-reply.py", stop_stdin(), home))


def test_reply_stops_at_deadline(fake: Fake, home: Path) -> None:
    ask_server(fake, deadline_s=1)
    fake.responses["wait"] = (200, {"state": "open", "answers": None, "reply": None, "source": None}, 0.1)
    write_daemon(home, fake.port)
    result, elapsed = run_hook_timed("refract-session-reply.py", stop_stdin(), home)
    assert_silent(result)
    assert elapsed < 20


def test_reply_empty_message_sends_no_request(fake: Fake, home: Path) -> None:
    ask_server(fake)
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-session-reply.py", stop_stdin(message="  "), home))
    assert fake.requests == []


def test_reply_daemon_down_is_silent(home: Path) -> None:
    write_daemon(home, 9)
    assert_silent(run_hook("refract-session-reply.py", stop_stdin(), home))


def test_reply_wrong_token_is_silent(fake: Fake, home: Path) -> None:
    fake.reply("/session-ask", {"error": "Unauthorized"}, status=401)
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-session-reply.py", stop_stdin(), home))


# session-input


def test_input_closes_the_session_asks(fake: Fake, home: Path) -> None:
    fake.reply("/session-ask/close", {"closed": 1})
    write_daemon(home, fake.port)
    result = run_hook("refract-session-input.py", {"session_id": "s1", "prompt": "hello"}, home)
    assert_silent(result)
    assert result.stderr == b""
    assert fake.requests == [{"path": "/session-ask/close", "auth": f"Bearer {TOKEN}", "body": {"session_id": "s1"}}]


def test_input_sends_the_prompt_id(fake: Fake, home: Path) -> None:
    fake.reply("/session-ask/close", {"closed": 1})
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-session-input.py", {"session_id": "s1", "prompt": "hello", "prompt_id": "p-1"}, home))
    assert [r["body"] for r in fake.requests] == [{"session_id": "s1", "prompt_id": "p-1"}]


def test_input_closes_also_for_a_task_notification_prompt(fake: Fake, home: Path) -> None:
    fake.reply("/session-ask/close", {"closed": 1})
    write_daemon(home, fake.port)
    prompt = "<task-notification>\n<summary>Stop hook feedback</summary>\n</task-notification>"
    event = {"session_id": "s1", "prompt": prompt, "prompt_id": "p-2"}
    assert_silent(run_hook("refract-session-input.py", event, home))
    assert fake.requests == [
        {"path": "/session-ask/close", "auth": f"Bearer {TOKEN}", "body": {"session_id": "s1", "prompt_id": "p-2"}}
    ]


def test_input_daemon_down_is_fast_and_silent(home: Path) -> None:
    write_daemon(home, 9)
    result, elapsed = run_hook_timed("refract-session-input.py", {"session_id": "s1", "prompt": "hi"}, home)
    assert_silent(result)
    assert elapsed < 2


def test_input_hung_daemon_returns_within_2_seconds(fake: Fake, home: Path) -> None:
    fake.reply("/session-ask/close", {"closed": 1}, delay=30)
    write_daemon(home, fake.port)
    result, elapsed = run_hook_timed("refract-session-input.py", {"session_id": "s1", "prompt": "hi"}, home)
    assert_silent(result)
    assert elapsed < 2


def test_input_wrong_token_is_silent(fake: Fake, home: Path) -> None:
    fake.reply("/session-ask/close", {"error": "Unauthorized"}, status=401)
    write_daemon(home, fake.port)
    assert_silent(run_hook("refract-session-input.py", {"session_id": "s1", "prompt": "hi"}, home))


def test_hook_scripts_are_stdlib_only_with_main_guard() -> None:
    import ast

    stdlib = set(sys.stdlib_module_names)
    for name in ("refract-ask-question.py", "refract-session-reply.py", "refract-session-input.py", "refract-daemon-base.py"):
        source = (HOOKS / name).read_text(encoding="utf-8")
        assert 'if __name__ == "__main__":' in source, name
        for node in ast.walk(ast.parse(source)):
            roots = (
                [a.name.split(".")[0] for a in node.names] if isinstance(node, ast.Import)
                else [node.module.split(".")[0]] if isinstance(node, ast.ImportFrom) and node.module and node.level == 0
                else []
            )
            assert set(roots) <= stdlib, (name, roots)


# daemon-base


def run_base(home: Path) -> subprocess.CompletedProcess[bytes]:
    full = {k: v for k, v in os.environ.items() if not k.startswith("REFRACT_")}
    full["REFRACT_HOME"] = str(home)
    return subprocess.run(
        [sys.executable, str(HOOKS / "refract-daemon-base.py")], capture_output=True, env=full, timeout=30, check=False,
    )


@pytest.mark.parametrize(("host", "expected"), [("127.0.0.1", b"http://127.0.0.1:8765\n"), ("::1", b"http://[::1]:8765\n"), ("localhost", b"http://localhost:8765\n")])
def test_daemon_base_prints_loopback_address_and_no_token(home: Path, host: str, expected: bytes) -> None:
    (home / "daemon.json").write_text(json.dumps({"host": host, "port": 8765, "ask_token": TOKEN, "mcp_token": TOKEN}), encoding="utf-8")
    result = run_base(home)
    assert result.returncode == 0
    assert result.stdout.replace(b"\r\n", b"\n") == expected
    assert TOKEN.encode() not in result.stdout + result.stderr


@pytest.mark.parametrize("data", [{"host": "0.0.0.0", "port": 8765}, {"host": "example.com", "port": 8765}, {"host": "127.0.0.1", "port": True}, {"host": "127.0.0.1"}, "not json"])
def test_daemon_base_prints_nothing_for_a_remote_or_malformed_daemon_json(home: Path, data: object) -> None:
    (home / "daemon.json").write_text(data if isinstance(data, str) else json.dumps(data), encoding="utf-8")
    result = run_base(home)
    assert (result.returncode, result.stdout) == (0, b"")


def test_daemon_base_prints_nothing_without_daemon_json(home: Path) -> None:
    result = run_base(home)
    assert (result.returncode, result.stdout) == (0, b"")
