"""Tests for refract board prompt, context, and post, and for the --job option."""

from __future__ import annotations

import io
import json
import sys
from typing import Any, Self
from urllib.error import HTTPError, URLError

import pytest

from refract import cli, host_tokens

TOKEN = "secret-worker-token"
HOST_TOKEN = "host-file-token"
MORE = "more posts remain: run refract board context again\n"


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


def host_job(
    monkeypatch, tmp_path, job_id: str = "host-job", *, host: str = "127.0.0.1", port: int = 9123, write: bool = True,
) -> str:
    """Point REFRACT_HOME at tmp_path with a daemon.json and, for a host job, its token file; set decoy ask variables."""
    monkeypatch.setenv("REFRACT_HOME", str(tmp_path))
    (tmp_path / "daemon.json").write_text(json.dumps({"token": "daemon-secret", "host": host, "port": port, "pid": 1}))
    if write:
        host_tokens.write_token(tmp_path, job_id, HOST_TOKEN)
    monkeypatch.setenv("REFRACT_ASK_URL", "http://127.0.0.1:1/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", "env-decoy-token")
    return job_id


def _run(
    monkeypatch, argv: list[str], reply: dict[str, Any], stdin: bytes = b"", *, env: bool = True,
) -> tuple[int, dict[str, Any]]:
    captured: dict[str, Any] = {}

    def fake_urlopen(request: Any, timeout: float | None = None) -> _Response:
        captured["url"] = request.full_url
        captured["payload"] = json.loads(request.data.decode("utf-8"))
        captured["timeout"] = timeout
        return _Response(reply)

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)
    if env:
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


def test_board_context_prints_each_post_and_the_more_line(monkeypatch, capsys):
    posts = [_post(), _post(id=4, phase=None, author_kind="coordinator", author_job_id=None, kind="decision", body="ok", mentions=[])]
    code, captured = _run(monkeypatch, ["board", "context"], {"board": "wave", "posts": posts, "more": False})
    assert code == 0
    assert captured["url"] == "http://127.0.0.1:8765/board/context"
    assert captured["payload"] == {"token": TOKEN}
    shown = (
        "--- post 3 phase 2 message from job:job-1 to phase:2 at 2026-12-19T00:00:00Z\nhello\n"
        "--- post 4 phase - decision from coordinator at 2026-12-19T00:00:00Z\nok\n"
    )
    assert capsys.readouterr().out == shown
    code, _captured = _run(monkeypatch, ["board", "context"], {"board": "wave", "posts": posts, "more": True})
    assert code == 0
    assert capsys.readouterr().out == shown + MORE


def test_board_read_is_removed(monkeypatch):
    monkeypatch.setenv("REFRACT_ASK_URL", "http://127.0.0.1:8765/ask")
    monkeypatch.setenv("REFRACT_ASK_TOKEN", TOKEN)
    with pytest.raises(SystemExit) as exit_info:
        cli.main(["board", "read"])
    assert exit_info.value.code == 2


@pytest.mark.parametrize(
    ("daemon_host", "base"),
    [("127.0.0.1", "http://127.0.0.1:9123"), ("localhost", "http://localhost:9123"), ("0.0.0.0", "http://127.0.0.1:9123"),
     ("::1", "http://[::1]:9123"), ("::", "http://[::1]:9123")],
)
def test_board_commands_with_job_use_daemon_json_and_the_token_file(monkeypatch, capsys, tmp_path, daemon_host, base):
    job = host_job(monkeypatch, tmp_path, host=daemon_host)
    code, captured = _run(monkeypatch, ["board", "prompt", "--job", job], {"post": _post(kind="prompt", body="Do it.\n")}, env=False)
    assert code == 0
    assert captured["url"] == f"{base}/board/prompt"
    assert captured["payload"] == {"token": HOST_TOKEN}
    assert capsys.readouterr().out == "Do it.\n"
    code, captured = _run(monkeypatch, ["board", "context", "--job", job], {"posts": [_post()], "more": False}, env=False)
    assert (code, captured["url"], captured["payload"]) == (0, f"{base}/board/context", {"token": HOST_TOKEN})
    assert "hello" in capsys.readouterr().out
    code, captured = _run(
        monkeypatch, ["board", "post", "--kind", "note", "--job", job], {"post": {"id": 9}}, stdin=b"done\n", env=False,
    )
    assert code == 0
    assert captured["url"] == f"{base}/board/post"
    assert captured["payload"] == {"token": HOST_TOKEN, "kind": "note", "body": "done\n", "mentions": []}
    assert capsys.readouterr().out == "post 9\n"


@pytest.mark.parametrize("failure", ["bad_id", "missing_file", "empty_file", "non_loopback", "no_daemon_file"])
def test_board_job_errors_exit_one_without_a_request_or_the_token(monkeypatch, capsys, tmp_path, failure):
    job = host_job(
        monkeypatch, tmp_path, host="192.0.2.10" if failure == "non_loopback" else "127.0.0.1",
        write=failure not in {"missing_file", "empty_file"},
    )
    if failure == "empty_file":
        host_tokens.token_path(tmp_path, job).parent.mkdir(parents=True)
        host_tokens.token_path(tmp_path, job).write_text("  \n")
    if failure == "no_daemon_file":
        (tmp_path / "daemon.json").unlink()
    if failure == "bad_id":
        job = "../" + job
    calls: list[object] = []
    monkeypatch.setattr(cli, "urlopen", lambda *args, **kwargs: calls.append(args))
    with pytest.raises(SystemExit) as exit_info:
        cli.main(["board", "context", "--job", job])
    assert exit_info.value.code == 1
    out = capsys.readouterr()
    assert calls == []
    assert out.out == ""
    assert out.err.strip()
    for secret in (HOST_TOKEN, "daemon-secret", "env-decoy-token"):
        assert secret not in out.err


def test_board_job_http_error_hides_the_host_token(monkeypatch, capsys, tmp_path):
    job = host_job(monkeypatch, tmp_path)

    def fake_urlopen(request: Any, timeout: float | None = None) -> Any:
        raise HTTPError(request.full_url, 403, "error", {}, io.BytesIO(json.dumps({"error": f"bad {HOST_TOKEN}"}).encode()))

    monkeypatch.setattr(cli, "urlopen", fake_urlopen)
    with pytest.raises(SystemExit) as exit_info:
        cli.main(["board", "prompt", "--job", job])
    assert exit_info.value.code == 1
    out = capsys.readouterr()
    assert out.err.strip()
    assert HOST_TOKEN not in out.err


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


def test_board_post_rejects_the_journal_kind(monkeypatch):
    monkeypatch.setattr(sys, "stdin", _stdin(b"body"))
    with pytest.raises(SystemExit) as exit_info:
        cli.main(["board", "post", "--kind", "journal"])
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
