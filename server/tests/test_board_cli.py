"""Tests for refract board prompt, read, and post."""

from __future__ import annotations

import io
import json
import sys
from typing import Any, Self
from urllib.error import HTTPError, URLError

import pytest

from refract import cli

TOKEN = "secret-worker-token"


class _Response:
    def __init__(self, payload: dict[str, Any]) -> None:
        self._data = json.dumps(payload).encode("utf-8")

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_exc: object) -> None:
        return None

    def read(self, *_args: object) -> bytes:
        return self._data


def _stdin(data: bytes) -> Any:
    return type("Stdin", (), {"buffer": io.BytesIO(data)})()


def _run(monkeypatch, argv: list[str], reply: dict[str, Any], stdin: bytes = b"") -> tuple[int, dict[str, Any]]:
    captured: dict[str, Any] = {}

    def fake_urlopen(request: Any, timeout: float | None = None) -> _Response:
        captured["url"] = request.full_url
        captured["payload"] = json.loads(request.data.decode("utf-8"))
        captured["timeout"] = timeout
        return _Response(reply)

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)
    monkeypatch.setenv("REFRACT_ASK_URL", "http://127.0.0.1:8765/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", TOKEN)
    monkeypatch.setattr(sys, "stdin", _stdin(stdin))
    with pytest.raises(SystemExit) as exit_info:
        cli.main(argv)
    return int(exit_info.value.code or 0), captured


def _post(**fields: Any) -> dict[str, Any]:
    base = {
        "id": 3, "phase": 2, "author_kind": "job", "author_job_id": "job-1", "kind": "message",
        "body": "hello\n", "mentions": ["phase:2"], "created_at": "2026-12-19T00:00:00Z",
    }
    return {**base, **fields}


def test_board_prompt_prints_the_prompt_body(monkeypatch, capsys):
    code, captured = _run(monkeypatch, ["board", "prompt"], {"post": _post(kind="prompt", body="Do phase 2.\n")})
    assert code == 0
    assert captured["url"] == "http://127.0.0.1:8765/board/prompt"
    assert captured["payload"] == {"token": TOKEN}
    assert capsys.readouterr().out == "Do phase 2.\n"


def test_board_read_sends_filters_and_prints_author_and_kind(monkeypatch, capsys):
    posts = [_post(), _post(id=4, phase=None, author_kind="coordinator", author_job_id=None, kind="decision", body="ok", mentions=[])]
    code, captured = _run(monkeypatch, ["board", "read", "--phase", "2", "--after", "1", "--mentions"], {"posts": posts})
    assert code == 0
    assert captured["url"] == "http://127.0.0.1:8765/board/read"
    assert captured["payload"] == {"token": TOKEN, "phase": 2, "after": 1, "mentions": True}
    assert capsys.readouterr().out == (
        "--- post 3 phase 2 message from job:job-1 to phase:2 at 2026-12-19T00:00:00Z\nhello\n"
        "--- post 4 phase - decision from coordinator at 2026-12-19T00:00:00Z\nok\n"
    )


def test_board_post_sends_utf8_stdin_and_mentions(monkeypatch, capsys):
    body = "Ghi chú: xong 日本語\n"
    code, captured = _run(
        monkeypatch, ["board", "post", "--kind", "note", "--to", "phase:2, role:review"], {"post": {"id": 7}},
        stdin=body.encode("utf-8"),
    )
    assert code == 0
    assert captured["url"] == "http://127.0.0.1:8765/board/post"
    assert captured["payload"] == {"token": TOKEN, "kind": "note", "body": body, "mentions": ["phase:2", "role:review"]}
    assert capsys.readouterr().out == "post 7\n"


def test_board_post_rejects_a_coordinator_kind(monkeypatch):
    with pytest.raises(SystemExit) as exit_info:
        cli.main(["board", "post", "--kind", "prompt"])
    assert exit_info.value.code == 2


@pytest.mark.parametrize("failure", ["missing_env", "bad_url", "http_token", "connection", "bad_reply", "bad_stdin"])
def test_board_errors_exit_one_without_the_token(monkeypatch, capsys, failure):
    def fake_urlopen(request: Any, timeout: float | None = None) -> Any:
        if failure == "http_token":
            raise HTTPError(request.full_url, 403, "error", {}, io.BytesIO(json.dumps({"error": f"bad {TOKEN}"}).encode()))
        if failure == "connection":
            raise URLError("refused")
        return _Response({"unexpected": True})

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)
    monkeypatch.setenv("REFRACT_ASK_URL", "ftp://host/ask" if failure == "bad_url" else "http://127.0.0.1:8765/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", TOKEN)
    if failure == "missing_env":
        monkeypatch.delenv("REFRACT_ASK_TOKEN")
    monkeypatch.setattr(sys, "stdin", _stdin(b"\xff" if failure == "bad_stdin" else b"text"))
    with pytest.raises(SystemExit) as exit_info:
        cli.main(["board", "post", "--kind", "note"] if failure == "bad_stdin" else ["board", "prompt"])
    assert exit_info.value.code == 1
    out = capsys.readouterr()
    assert out.out == ""
    assert out.err.strip()
    assert TOKEN not in out.err
