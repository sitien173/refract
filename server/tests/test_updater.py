"""Updater version-check, cache, and CLI tests. Every path stays under tmp_path."""

from __future__ import annotations

import functools
import hashlib
import http.client
import http.server
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import threading
import zipfile
from collections.abc import Iterator
from pathlib import Path
from typing import Any, Self
from urllib.error import HTTPError, URLError
from urllib.request import Request

import pytest

from refract import cli, installer, updater
from tests.host_stubs import Env


@pytest.fixture
def env(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Env:
    e = Env(tmp_path)
    monkeypatch.setenv("REFRACT_HOME", str(e.refract_home))
    monkeypatch.setenv("HOME", str(e.home))
    monkeypatch.setattr(Path, "home", lambda: e.home)
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.5.0")
    return e


@pytest.fixture(autouse=True)
def _no_network(monkeypatch: pytest.MonkeyPatch) -> None:
    def refuse(*_a: Any, **_k: Any):
        raise AssertionError("unexpected network call")

    monkeypatch.setattr(updater, "_open_release", refuse)
    monkeypatch.setattr(cli, "urlopen", refuse)


# --- release check ------------------------------------------------------


class FakeResponse:
    def __init__(self, body: bytes) -> None:
        self.body = body

    def read(self, size: int = -1) -> bytes:
        return self.body if size < 0 else self.body[:size]

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_a: object) -> None:
        return None


def release(monkeypatch: pytest.MonkeyPatch, body: Any = None, exc: Exception | None = None) -> list[Request]:
    seen: list[Request] = []

    def fake(request: Request, timeout: float):
        seen.append(request)
        if exc is not None:
            raise exc
        raw = body if isinstance(body, bytes) else json.dumps(body).encode()
        return FakeResponse(raw)

    monkeypatch.setattr(updater, "_open_release", fake)
    return seen


def test_release_newer_with_v_prefix(monkeypatch: pytest.MonkeyPatch) -> None:
    seen = release(monkeypatch, {"tag_name": "v2.6.0"})
    result = updater.check_release("2.5.0")
    assert (result.state, result.version) == ("update", "2.6.0")
    assert seen[0].full_url == updater.RELEASE_URL


def test_release_newer_without_prefix_compares_integers(monkeypatch: pytest.MonkeyPatch) -> None:
    release(monkeypatch, {"tag_name": "2.10.0"})
    assert updater.check_release("2.9.0").state == "update"


def test_release_equal(monkeypatch: pytest.MonkeyPatch) -> None:
    release(monkeypatch, {"tag_name": "v2.5.0"})
    assert updater.check_release("2.5.0").state == "current"


def test_release_older(monkeypatch: pytest.MonkeyPatch) -> None:
    release(monkeypatch, {"tag_name": "v2.4.9"})
    assert updater.check_release("2.5.0").state == "current"


@pytest.mark.parametrize("flag", ["draft", "prerelease"])
def test_release_draft_and_prerelease_ignored(monkeypatch: pytest.MonkeyPatch, flag: str) -> None:
    release(monkeypatch, {"tag_name": "v9.0.0", flag: True})
    result = updater.check_release("2.5.0")
    assert (result.state, result.version) == ("current", None)


@pytest.mark.parametrize("tag", ["v2.6", "v1.2.3-rc1", "latest", "v1.2.3\n", "v1.2.3; rm -rf /", "", "V1.2.3"])
def test_release_invalid_tag_is_failed(monkeypatch: pytest.MonkeyPatch, tag: str) -> None:
    release(monkeypatch, {"tag_name": tag})
    result = updater.check_release("2.5.0")
    assert (result.state, result.detail, result.version) == ("failed", "cannot check", None)


def test_release_404_is_current(monkeypatch: pytest.MonkeyPatch) -> None:
    release(monkeypatch, exc=HTTPError(updater.RELEASE_URL, 404, "nf", {}, None))  # type: ignore[arg-type]
    assert updater.check_release("2.5.0").state == "current"


@pytest.mark.parametrize("code", [403, 429, 500])
def test_release_http_errors_fail(monkeypatch: pytest.MonkeyPatch, code: int) -> None:
    release(monkeypatch, exc=HTTPError(updater.RELEASE_URL, code, "x", {}, None))  # type: ignore[arg-type]
    result = updater.check_release("2.5.0")
    assert (result.state, result.detail) == ("failed", "cannot check")


def test_release_url_error_fails(monkeypatch: pytest.MonkeyPatch) -> None:
    release(monkeypatch, exc=URLError("offline"))
    assert updater.check_release("2.5.0").state == "failed"


@pytest.mark.parametrize("body", [b"{not json", b"[]", b'{"tag_name": 5}', b"null"])
def test_release_malformed_body_fails(monkeypatch: pytest.MonkeyPatch, body: bytes) -> None:
    release(monkeypatch, body=body)
    assert updater.check_release("2.5.0").state == "failed"


def test_release_oversized_body_fails(monkeypatch: pytest.MonkeyPatch) -> None:
    padding = " " * (updater.MAX_RELEASE_BYTES + 1)
    response = FakeResponse((json.dumps({"tag_name": "v9.9.9"}) + padding).encode())
    sizes: list[int] = []
    read = response.read
    response.read = lambda size=-1: (sizes.append(size), read(size))[1]  # type: ignore[method-assign]
    monkeypatch.setattr(updater, "_open_release", lambda _request, _timeout: response)
    assert updater.check_release("2.5.0").state == "failed"
    assert sizes == [updater.MAX_RELEASE_BYTES + 1]


def test_release_body_at_limit_is_accepted(monkeypatch: pytest.MonkeyPatch) -> None:
    raw = json.dumps({"tag_name": "v9.9.9"}).encode()
    release(monkeypatch, body=raw + b" " * (updater.MAX_RELEASE_BYTES - len(raw)))
    assert updater.check_release("2.5.0").state == "update"


def test_release_unknown_installed_version_fails(monkeypatch: pytest.MonkeyPatch) -> None:
    release(monkeypatch, {"tag_name": "v9.9.9"})
    assert updater.check_release(None).state == "failed"


@pytest.mark.parametrize("target", ["https://evil.example/x", "http://api.github.com/x", "https://api.github.com.evil.example/x"])
def test_redirect_handler_refuses_other_hosts(target: str) -> None:
    handler = updater._SameHostRedirect()
    request = Request(updater.RELEASE_URL)
    with pytest.raises(URLError):
        handler.redirect_request(request, None, 302, "Found", {}, target)


def test_redirect_handler_allows_same_host() -> None:
    handler = updater._SameHostRedirect()
    new = handler.redirect_request(
        Request(updater.RELEASE_URL), None, 302, "Found", {}, "https://api.github.com/repos/other"
    )
    assert new is not None
    assert new.full_url == "https://api.github.com/repos/other"


def test_release_cross_host_redirect_fails(monkeypatch: pytest.MonkeyPatch) -> None:
    release(monkeypatch, exc=URLError("cross-host redirect refused"))
    assert updater.check_release("2.5.0").state == "failed"


# --- update CLI & check behavior ---------------------------------------


SCRIPTS = "https://raw.githubusercontent.com/sitien173/refract/main/scripts"
EXPECTED_COMMANDS = [
    f'server: powershell -ExecutionPolicy Bypass -c "irm {SCRIPTS}/install.ps1 | iex"'
    if os.name == "nt"
    else f"server: curl -fsSL {SCRIPTS}/install.sh | sh",
    "claude: claude plugin marketplace update refract && claude plugin update refract@refract",
]


def _run_cli(argv: list[str]) -> int:
    with pytest.raises(SystemExit) as exc_info:
        cli.main(argv)
    assert isinstance(exc_info.value.code, int)
    return exc_info.value.code


def test_update_prints_status_line_and_two_commands(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    seen = release(monkeypatch, {"tag_name": "v2.6.0"})
    code = _run_cli(["update"])
    assert code == 0
    assert len(seen) == 1
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 3
    assert "2.6.0" in lines[0]
    assert lines[1:] == EXPECTED_COMMANDS
    cache = json.loads((env.refract_home / updater.CACHE_NAME).read_text())
    assert set(cache.keys()) == {"schema", "checked_at", "latest_version", "update_available"}
    assert cache["schema"] == 1
    assert cache["latest_version"] == "2.6.0"
    assert cache["update_available"] is True


def test_update_check_failed_still_prints_two_commands_and_exits_0(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    release(monkeypatch, exc=URLError("offline"))
    code = _run_cli(["update"])
    assert code == 0
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 3
    assert "failed" in lines[0].lower()
    assert lines[1:] == EXPECTED_COMMANDS


def test_update_check_writes_schema_1_cache_and_prints_nothing(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    seen = release(monkeypatch, {"tag_name": "v2.5.0"})
    code = _run_cli(["update", "--check"])
    assert code == 0
    assert len(seen) == 1
    assert capsys.readouterr().out == ""
    cache = json.loads((env.refract_home / updater.CACHE_NAME).read_text())
    assert set(cache.keys()) == {"schema", "checked_at", "latest_version", "update_available"}
    assert cache["schema"] == 1
    assert isinstance(cache["checked_at"], (int, float))
    assert cache["latest_version"] == "2.5.0"
    assert cache["update_available"] is False


def test_update_check_within_24h_makes_no_request_and_prints_nothing(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    seen = release(monkeypatch, {"tag_name": "v9.9.9"})
    now = 1_700_000_000.0
    updater.write_cache(
        env.refract_home / updater.CACHE_NAME,
        {"schema": 1, "checked_at": now - 3600, "latest_version": "2.5.0", "update_available": False},
    )
    monkeypatch.setattr(updater.time, "time", lambda: now)
    code = _run_cli(["update", "--check"])
    assert code == 0
    assert seen == []
    assert capsys.readouterr().out == ""


def test_update_check_after_24h_refreshes_cache(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    seen = release(monkeypatch, {"tag_name": "v2.7.0"})
    now = 1_700_000_000.0
    updater.write_cache(
        env.refract_home / updater.CACHE_NAME,
        {"schema": 1, "checked_at": now - updater.CHECK_TTL_S - 1, "latest_version": "2.5.0", "update_available": False},
    )
    monkeypatch.setattr(updater.time, "time", lambda: now)
    code = _run_cli(["update", "--check"])
    assert code == 0
    assert len(seen) == 1
    assert capsys.readouterr().out == ""
    cache = json.loads((env.refract_home / updater.CACHE_NAME).read_text())
    assert cache["latest_version"] == "2.7.0"
    assert cache["update_available"] is True


def test_update_check_with_held_lock_exits_0_without_request(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    seen = release(monkeypatch, {"tag_name": "v9.9.9"})
    with installer._file_lock(env.refract_home / "update-check.lock") as held:
        assert held
        code = _run_cli(["update", "--check"])
    assert code == 0
    assert seen == []
    assert capsys.readouterr().out == ""


def test_update_force_exits_2_with_argument_error(capsys: pytest.CaptureFixture[str]) -> None:
    with pytest.raises(SystemExit) as exc_info:
        cli.main(["update", "--force"])
    assert exc_info.value.code == 2
    assert "--force" in capsys.readouterr().err


def test_incomplete_read_returns_failed_and_keeps_check_silent(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    class BrokenResponse:
        def read(self, _size: int = -1) -> bytes:
            raise http.client.IncompleteRead(b'{"tag_name":')

        def __enter__(self) -> Self:
            return self

        def __exit__(self, *_a: object) -> None:
            return None

    monkeypatch.setattr(updater, "_open_release", lambda _req, _timeout: BrokenResponse())
    assert _run_cli(["update"]) == 0
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 3
    assert "failed" in lines[0].lower()
    assert lines[1:] == EXPECTED_COMMANDS

    assert _run_cli(["update", "--check"]) == 0
    assert capsys.readouterr().out == ""


def test_oversized_tag_component_is_failed(monkeypatch: pytest.MonkeyPatch) -> None:
    release(monkeypatch, {"tag_name": f"v{'9' * 5000}.0.0"})
    result = updater.check_release("2.5.0")
    assert (result.state, result.detail, result.version) == ("failed", "cannot check", None)


# --- opt-out, cache preservation, safe read, notification claim --------


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        (None, False),
        ("", False),
        ("0", False),
        ("false", False),
        ("no", False),
        ("off", False),
        ("1", True),
        ("true", True),
        ("TRUE", True),
        ("True", True),
        ("yes", True),
        ("YES", True),
        ("Yes", True),
    ],
    ids=[
        "unset",
        "empty",
        "zero",
        "false",
        "no",
        "off",
        "one",
        "true",
        "TRUE",
        "True",
        "yes",
        "YES",
        "Yes",
    ],
)
def test_update_check_disabled_honors_env_values(
    monkeypatch: pytest.MonkeyPatch, raw: str | None, expected: bool
) -> None:
    if raw is None:
        monkeypatch.delenv("REFRACT_NO_UPDATE_CHECK", raising=False)
    else:
        monkeypatch.setenv("REFRACT_NO_UPDATE_CHECK", raw)
    assert updater.update_check_disabled() is expected


def test_run_check_uses_explicit_home(
    env: Env, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    custom_home = tmp_path / "custom-home"
    seen = release(monkeypatch, {"tag_name": "v2.6.0"})
    assert updater.run_check(now=lambda: 1_700_000_000.0, home=custom_home) == 0
    assert len(seen) == 1
    assert not (env.refract_home / updater.CACHE_NAME).exists()
    cache = json.loads((custom_home / updater.CACHE_NAME).read_text(encoding="utf-8"))
    assert set(cache.keys()) == {"schema", "checked_at", "latest_version", "update_available"}
    assert cache == {
        "schema": 1,
        "checked_at": 1_700_000_000.0,
        "latest_version": "2.6.0",
        "update_available": True,
    }


def test_run_check_failed_request_keeps_previous_latest_version(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    now = 1_700_000_000.0
    cache_path = env.refract_home / updater.CACHE_NAME
    updater.write_cache(
        cache_path,
        {
            "schema": 1,
            "checked_at": now - updater.CHECK_TTL_S - 10,
            "latest_version": "2.6.0",
            "update_available": True,
        },
    )
    mid_request_cache: dict[str, Any] = {}

    def failing_open(_request: Request, _timeout: float) -> Any:
        mid_request_cache.update(json.loads(cache_path.read_text(encoding="utf-8")))
        raise URLError("offline")

    monkeypatch.setattr(updater, "_open_release", failing_open)
    assert updater.run_check(now=lambda: now, home=env.refract_home) == 0

    assert mid_request_cache == {
        "schema": 1,
        "checked_at": now,
        "latest_version": "2.6.0",
        "update_available": True,
    }
    after = json.loads(cache_path.read_text(encoding="utf-8"))
    assert set(after.keys()) == {"schema", "checked_at", "latest_version", "update_available"}
    assert after == {
        "schema": 1,
        "checked_at": now,
        "latest_version": "2.6.0",
        "update_available": True,
    }


def test_run_check_failed_request_recomputes_update_available_after_upgrade(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    now = 1_700_000_000.0
    cache_path = env.refract_home / updater.CACHE_NAME
    updater.write_cache(
        cache_path,
        {
            "schema": 1,
            "checked_at": now - updater.CHECK_TTL_S - 10,
            "latest_version": "2.6.0",
            "update_available": True,
        },
    )
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.6.0")
    release(monkeypatch, exc=URLError("offline"))

    assert updater.run_check(now=lambda: now, home=env.refract_home) == 0
    after = json.loads(cache_path.read_text(encoding="utf-8"))
    assert set(after.keys()) == {"schema", "checked_at", "latest_version", "update_available"}
    assert after == {
        "schema": 1,
        "checked_at": now,
        "latest_version": "2.6.0",
        "update_available": False,
    }


@pytest.mark.parametrize(
    "raw_cache",
    [
        '{"schema": true, "checked_at": 1700000000.0, "latest_version": "2.9.0", "update_available": true}',
        '{"schema": 1, "checked_at": true, "latest_version": "2.6.0", "update_available": true}',
        f'{{"schema": 1, "checked_at": {"9" * 400}, "latest_version": "2.6.0", "update_available": true}}',
        '{"schema": 1, "checked_at": NaN, "latest_version": "2.6.0", "update_available": true}',
    ],
    ids=["schema_bool", "checked_at_bool", "checked_at_overflow", "checked_at_nan"],
)
def test_run_check_handles_malformed_schema_and_checked_at_safely(
    env: Env, monkeypatch: pytest.MonkeyPatch, raw_cache: str
) -> None:
    now = 1_700_000_000.0
    env.refract_home.mkdir(parents=True, exist_ok=True)
    cache_path = env.refract_home / updater.CACHE_NAME
    cache_path.write_text(raw_cache, encoding="utf-8")
    seen = release(monkeypatch, {"tag_name": "v2.7.0"})

    assert updater.run_check(now=lambda: now, home=env.refract_home) == 0
    assert len(seen) == 1
    after = json.loads(cache_path.read_text(encoding="utf-8"))
    assert after == {
        "schema": 1,
        "checked_at": now,
        "latest_version": "2.7.0",
        "update_available": True,
    }


def test_write_cache_uses_path_name_prefix_utf8_and_refuses_junctions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    seen_prefixes: list[str] = []
    real_mkstemp = tempfile.mkstemp

    def recording_mkstemp(*args: Any, **kwargs: Any) -> tuple[int, str]:
        seen_prefixes.append(str(kwargs.get("prefix", "")))
        return real_mkstemp(*args, **kwargs)

    monkeypatch.setattr(updater.tempfile, "mkstemp", recording_mkstemp)
    target = tmp_path / "update-notified.json"
    updater.write_cache(target, {"schema": 1, "notified_version": "2.6.0"})
    assert seen_prefixes == [".update-notified.json-"]
    assert json.loads(target.read_text(encoding="utf-8"))["notified_version"] == "2.6.0"

    # Windows junction target must be refused.
    junction_target = tmp_path / "junction.json"
    monkeypatch.setattr(os.path, "isjunction", lambda p: Path(p) == junction_target)
    with pytest.raises(OSError):
        updater.write_cache(junction_target, {"schema": 1})
    assert not junction_target.exists()


def test_write_cache_retries_replace_on_permission_error(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    real_replace = os.replace
    calls: list[int] = []

    def flaky_replace(src: Any, dst: Any) -> None:
        calls.append(1)
        if len(calls) == 1:
            raise PermissionError(13, "Access is denied")
        real_replace(src, dst)

    monkeypatch.setattr(updater.os, "replace", flaky_replace)
    target = tmp_path / "update-check.json"
    updater.write_cache(target, {"schema": 1, "notified_version": "2.6.0"})
    assert len(calls) == 2
    assert json.loads(target.read_text(encoding="utf-8")) == {
        "schema": 1,
        "notified_version": "2.6.0",
    }


def test_write_cache_raises_and_cleans_up_when_replace_stays_denied(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def denied_replace(_src: Any, _dst: Any) -> None:
        raise PermissionError(13, "Access is denied")

    monkeypatch.setattr(updater.os, "replace", denied_replace)
    monkeypatch.setattr(updater.time, "sleep", lambda _s: None)
    target = tmp_path / "update-check.json"
    with pytest.raises(PermissionError):
        updater.write_cache(target, {"schema": 1})
    assert list(tmp_path.iterdir()) == []


def test_write_cache_refuses_symlink(tmp_path: Path) -> None:
    real_file = tmp_path / "real.json"
    real_file.write_text('{"keep": true}', encoding="utf-8")
    link_file = tmp_path / "linked.json"
    try:
        link_file.symlink_to(real_file)
    except OSError:
        pytest.skip("symlinks are not available")
    with pytest.raises(OSError):
        updater.write_cache(link_file, {"schema": 1})
    assert link_file.is_symlink()
    assert real_file.read_text(encoding="utf-8") == '{"keep": true}'


def test_read_update_status_returns_newer_version_and_compares_integers(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    updater.write_cache(
        env.refract_home / updater.CACHE_NAME,
        {"schema": 1, "checked_at": 1_700_000_000.0, "latest_version": "2.6.0", "update_available": True},
    )
    assert updater.read_update_status(env.refract_home) == "2.6.0"

    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.9.0")
    updater.write_cache(
        env.refract_home / updater.CACHE_NAME,
        {"schema": 1, "checked_at": 1_700_000_000.0, "latest_version": "2.10.0", "update_available": False},
    )
    assert updater.read_update_status(env.refract_home) == "2.10.0"


def test_read_update_status_missing_cache_returns_none(env: Env) -> None:
    assert updater.read_update_status(env.refract_home) is None


@pytest.mark.parametrize(
    "raw",
    [
        "{not json",
        "[]",
        "null",
        '"2.6.0"',
        '{"schema": true, "latest_version": "2.6.0", "update_available": true}',
        '{"schema": 2, "latest_version": "2.6.0", "update_available": true}',
        '{"schema": 1.0, "latest_version": "2.6.0", "update_available": true}',
        '{"schema": "1", "latest_version": "2.6.0", "update_available": true}',
        '{"latest_version": "2.6.0", "update_available": true}',
        '{"schema": 1, "latest_version": "v2.6.0", "update_available": true}',
        '{"schema": 1, "latest_version": "2.6.0-rc1", "update_available": true}',
        '{"schema": 1, "latest_version": "2.6", "update_available": true}',
        '{"schema": 1, "latest_version": "2.6.0\\n", "update_available": true}',
        '{"schema": 1, "latest_version": 260, "update_available": true}',
        '{"schema": 1, "latest_version": null, "update_available": true}',
        '{"schema": 1, "latest_version": "2.5.0", "update_available": true}',
        '{"schema": 1, "latest_version": "2.4.9", "update_available": true}',
    ],
    ids=[
        "corrupt_json",
        "json_array",
        "json_null",
        "json_string",
        "schema_bool_true",
        "schema_2",
        "schema_float",
        "schema_string",
        "schema_missing",
        "version_v_prefix",
        "version_prerelease",
        "version_two_parts",
        "version_newline",
        "version_int",
        "version_null",
        "version_equal",
        "version_older",
    ],
)
def test_read_update_status_rejects_invalid_and_not_newer_caches(env: Env, raw: str) -> None:
    env.refract_home.mkdir(parents=True, exist_ok=True)
    (env.refract_home / updater.CACHE_NAME).write_text(raw, encoding="utf-8")
    assert updater.read_update_status(env.refract_home) is None


def test_read_update_status_rejects_junction_non_regular_and_oversized(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    env.refract_home.mkdir(parents=True, exist_ok=True)
    cache_path = env.refract_home / updater.CACHE_NAME

    # Regular file at exact 64 KiB limit is accepted; 64 KiB + 1 byte is rejected.
    base = json.dumps({"schema": 1, "checked_at": 1_700_000_000.0, "latest_version": "2.6.0", "update_available": True}).encode()
    cache_path.write_bytes(base + b" " * (updater.CACHE_MAX_BYTES - len(base)))
    assert updater.read_update_status(env.refract_home) == "2.6.0"

    cache_path.write_bytes(base + b" " * (updater.CACHE_MAX_BYTES + 1 - len(base)))
    assert updater.read_update_status(env.refract_home) is None

    # Junction check (simulates Windows where O_NOFOLLOW is absent)
    cache_path.write_bytes(base)
    with monkeypatch.context() as mp:
        mp.setattr(os.path, "isjunction", lambda p: Path(p) == cache_path)
        assert updater.read_update_status(env.refract_home) is None

    # Windows-like environment without O_NOFOLLOW / O_NONBLOCK still reads regular files.
    with monkeypatch.context() as mp:
        mp.delattr(os, "O_NOFOLLOW", raising=False)
        mp.delattr(os, "O_NONBLOCK", raising=False)
        assert updater.read_update_status(env.refract_home) == "2.6.0"

    # Deeply nested JSON triggering RecursionError returns None.
    cache_path.write_text("[" * 5000 + "]" * 5000, encoding="utf-8")
    assert updater.read_update_status(env.refract_home) is None

    # Directory (not a regular file)
    cache_path.unlink()
    cache_path.mkdir()
    assert updater.read_update_status(env.refract_home) is None
    cache_path.rmdir()

    # POSIX FIFO (must not block and must return None)
    if hasattr(os, "mkfifo"):
        os.mkfifo(cache_path)
        assert updater.read_update_status(env.refract_home) is None
        cache_path.unlink()


def test_read_update_status_rejects_symlink(
    env: Env, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    env.refract_home.mkdir(parents=True, exist_ok=True)
    cache_path = env.refract_home / updater.CACHE_NAME
    real_cache = tmp_path / "real-cache.json"
    real_cache.write_text(
        json.dumps({"schema": 1, "checked_at": 1_700_000_000.0, "latest_version": "2.6.0", "update_available": True}),
        encoding="utf-8",
    )
    try:
        cache_path.symlink_to(real_cache)
    except OSError:
        pytest.skip("symlinks are not available")

    assert updater.read_update_status(env.refract_home) is None

    # Windows-like environment without O_NOFOLLOW / O_NONBLOCK also blocks symlinks.
    monkeypatch.delattr(os, "O_NOFOLLOW", raising=False)
    monkeypatch.delattr(os, "O_NONBLOCK", raising=False)
    assert updater.read_update_status(env.refract_home) is None


def test_read_json_file_rejects_stat_mismatch_after_open(
    env: Env, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    env.refract_home.mkdir(parents=True, exist_ok=True)
    cache_path = env.refract_home / updater.CACHE_NAME
    cache_path.write_text(
        json.dumps({"schema": 1, "checked_at": 1_700_000_000.0, "latest_version": "2.6.0", "update_available": True}),
        encoding="utf-8",
    )
    other_file = tmp_path / "other.json"
    other_file.write_text("{}", encoding="utf-8")
    real_lstat = os.lstat
    other_stat = real_lstat(other_file)

    def mismatched_lstat(p: Any, *args: Any, **kwargs: Any) -> os.stat_result:
        if isinstance(p, (str, os.PathLike)) and Path(p) == cache_path:
            return other_stat
        return real_lstat(p, *args, **kwargs)

    monkeypatch.setattr(updater.os, "lstat", mismatched_lstat)
    assert updater._read_json_file(cache_path) is None
    assert updater.read_update_status(env.refract_home) is None


def test_read_update_status_returns_none_when_installed_version_unknown(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    updater.write_cache(
        env.refract_home / updater.CACHE_NAME,
        {"schema": 1, "checked_at": 1_700_000_000.0, "latest_version": "2.6.0", "update_available": True},
    )
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "invalid")
    assert updater.read_update_status(env.refract_home) is None


def test_claim_update_notification_claims_once_per_version_and_respects_lock(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    now = 1_700_000_123.0
    monkeypatch.setattr(updater.time, "time", lambda: now)
    notified_path = env.refract_home / updater.NOTIFIED_NAME

    assert updater.claim_update_notification(env.refract_home, "2.6.0") is True
    data = json.loads(notified_path.read_text(encoding="utf-8"))
    assert data == {"schema": 1, "notified_version": "2.6.0", "notified_at": now}

    # Same version and older version are rejected without changing stored version.
    assert updater.claim_update_notification(env.refract_home, "2.6.0") is False
    assert updater.claim_update_notification(env.refract_home, "2.5.9") is False
    assert json.loads(notified_path.read_text(encoding="utf-8"))["notified_version"] == "2.6.0"

    # Newer version using integer comparison (2.10.0 > 2.6.0) succeeds once.
    assert updater.claim_update_notification(env.refract_home, "2.10.0") is True
    assert json.loads(notified_path.read_text(encoding="utf-8"))["notified_version"] == "2.10.0"
    assert updater.claim_update_notification(env.refract_home, "2.10.0") is False

    # Invalid version never claims or writes.
    assert updater.claim_update_notification(env.refract_home, "v9.9.9") is False
    assert json.loads(notified_path.read_text(encoding="utf-8"))["notified_version"] == "2.10.0"

    # Held lock returns False without updating the file.
    with installer._file_lock(env.refract_home / "update-notified.lock") as held:
        assert held
        assert updater.claim_update_notification(env.refract_home, "3.0.0") is False
    assert json.loads(notified_path.read_text(encoding="utf-8"))["notified_version"] == "2.10.0"

    # Corrupt or schema: true regular file is replaced cleanly on claim.
    notified_path.write_text('{"schema": true, "notified_version": "9.9.9"}', encoding="utf-8")
    assert updater.claim_update_notification(env.refract_home, "3.1.0") is True
    assert json.loads(notified_path.read_text(encoding="utf-8"))["notified_version"] == "3.1.0"


def test_claim_update_notification_refuses_symlink(env: Env, tmp_path: Path) -> None:
    env.refract_home.mkdir(parents=True, exist_ok=True)
    notified_path = env.refract_home / updater.NOTIFIED_NAME
    real_notified = tmp_path / "real-notified.json"
    real_notified.write_text('{"keep": true}', encoding="utf-8")
    try:
        notified_path.symlink_to(real_notified)
    except OSError:
        pytest.skip("symlinks are not available")
    assert updater.claim_update_notification(env.refract_home, "4.0.0") is False
    assert notified_path.is_symlink()
    assert real_notified.read_text(encoding="utf-8") == '{"keep": true}'


def test_claim_update_notification_returns_false_when_is_link_raises_permission_error(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    def deny(_path: Path) -> bool:
        raise PermissionError("access denied")

    monkeypatch.setattr(updater, "_is_link", deny)
    assert updater.claim_update_notification(env.refract_home, "2.6.0") is False


def test_run_check_refuses_symlink_cache(
    env: Env, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    now = 1_700_000_000.0
    env.refract_home.mkdir(parents=True, exist_ok=True)
    cache_path = env.refract_home / updater.CACHE_NAME

    real_file = tmp_path / "real-target.json"
    real_file.write_text('{"keep": true}', encoding="utf-8")
    try:
        cache_path.symlink_to(real_file)
    except OSError:
        pytest.skip("symlinks are not available")
    seen = release(monkeypatch, {"tag_name": "v2.9.0"})
    assert updater.run_check(now=lambda: now, home=env.refract_home) == 0
    assert seen == []
    assert cache_path.is_symlink()
    assert real_file.read_text(encoding="utf-8") == '{"keep": true}'


def test_run_check_ignores_bool_schema_version_on_failure(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    now = 1_700_000_000.0
    env.refract_home.mkdir(parents=True, exist_ok=True)
    cache_path = env.refract_home / updater.CACHE_NAME
    cache_path.write_text(
        json.dumps({"schema": True, "checked_at": now - updater.CHECK_TTL_S - 10, "latest_version": "9.9.9", "update_available": True}),
        encoding="utf-8",
    )
    release(monkeypatch, exc=URLError("offline"))
    assert updater.run_check(now=lambda: now, home=env.refract_home) == 0
    after = json.loads(cache_path.read_text(encoding="utf-8"))
    assert after == {
        "schema": 1,
        "checked_at": now,
        "latest_version": None,
        "update_available": False,
    }


def test_run_check_returns_zero_when_is_link_raises_permission_error(
    env: Env, monkeypatch: pytest.MonkeyPatch
) -> None:
    seen = release(monkeypatch, {"tag_name": "v2.9.0"})

    def deny(_path: Path) -> bool:
        raise PermissionError("access denied")

    monkeypatch.setattr(updater, "_is_link", deny)
    assert updater.run_check(now=lambda: 1_700_000_000.0, home=env.refract_home) == 0
    assert seen == []


# --- move to the Rust server --------------------------------------------


class Move:
    """A `uv tool` install whose network, programs, daemon, and service are fakes."""

    def __init__(self, env: Env, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
        self.monkeypatch = monkeypatch
        self.calls: list[tuple[str, ...]] = []
        self.envs: list[dict[str, str]] = []
        self.requests: list[str] = []
        self.script: bytes | Exception = b"script body"
        self.script_code = 0
        self.version_reply: tuple[int, str] = (0, "refract 2.6.0\n")
        self.binary = env.home / ".refract" / "bin" / updater._BINARY_NAME
        prefix = tmp_path / "tools" / "refract"
        prefix.mkdir(parents=True)
        self.entry = tmp_path / "bin" / "refract.exe"
        (prefix / "uv-receipt.toml").write_text(
            f"[tool]\nentrypoints = [{{ name = 'refract', install-path = '{self.entry}' }}]\n", encoding="utf-8"
        )
        monkeypatch.setattr(sys, "prefix", str(prefix))
        monkeypatch.delenv("REFRACT_INSTALL_DIR", raising=False)
        monkeypatch.setattr(updater, "_open_release", self.open)
        monkeypatch.setattr(updater, "_daemon_running", lambda: False)
        monkeypatch.setattr(updater, "_service_installed", lambda: False)
        monkeypatch.setattr(updater.shutil, "which", lambda name: f"/bin/{name}")
        monkeypatch.setattr(updater.subprocess, "run", self.run)
        monkeypatch.setattr(updater.subprocess, "Popen", self.popen)

    def open(self, request: Request, _timeout: float) -> FakeResponse:
        self.requests.append(request.full_url)
        if request.full_url == updater.RELEASE_URL:
            return FakeResponse(b'{"tag_name": "v2.6.0"}')
        if isinstance(self.script, Exception):
            raise self.script
        return FakeResponse(self.script)

    def run(self, argv: list[str], **options: Any) -> subprocess.CompletedProcess[str]:
        if argv[-1] == "--version":
            self.calls.append(("version", argv[0]))
            return subprocess.CompletedProcess(argv, *self.version_reply)
        if argv[1:] == ["tool", "uninstall", "refract"]:
            self.calls.append(("uninstall", argv[0]))
            return subprocess.CompletedProcess(argv, 0)
        assert Path(argv[-1]).read_bytes() == self.script
        self.calls.append(("script", Path(argv[-1]).name))
        self.envs.append(options["env"])
        return subprocess.CompletedProcess(argv, self.script_code)

    def popen(self, argv: list[str], **options: Any) -> None:
        self.calls.append(("helper", argv[0]))
        self.envs.append(options["env"])

    def names(self) -> list[str]:
        return [call[0] for call in self.calls]


@pytest.fixture
def move(env: Env, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Move:
    return Move(env, tmp_path, monkeypatch)


REMOVAL = "helper" if os.name == "nt" else "uninstall"


def test_update_moves_a_uv_install_to_the_binary(move: Move, capsys: pytest.CaptureFixture[str]) -> None:
    assert _run_cli(["update"]) == 0
    assert move.calls[:2] == [("script", updater._SCRIPT_NAME), ("version", str(move.binary))]
    assert move.names() == ["script", "version", REMOVAL]
    assert move.requests == [updater.RELEASE_URL, f"{updater.SCRIPTS_URL}/v2.6.0/scripts/{updater._SCRIPT_NAME}"]
    assert move.envs[0]["REFRACT_VERSION"] == "2.6.0"
    assert move.envs[0]["REFRACT_INSTALL_DIR"] == str(move.binary.parent)
    out = capsys.readouterr().out
    assert EXPECTED_COMMANDS[1] in out
    assert "server:" not in out
    assert str(move.binary) in out


@pytest.mark.skipif(os.name != "nt", reason="Windows removes the uv install after the command ends")
def test_update_gives_the_windows_helper_the_programs_to_wait_for(move: Move) -> None:
    assert _run_cli(["update"]) == 0
    helper = move.envs[-1]
    assert helper["REFRACT_MOVE_PID"] == str(os.getpid())
    assert helper["REFRACT_MOVE_ENVIRONMENT"] == sys.prefix
    assert helper["REFRACT_MOVE_ENTRY"] == str(move.entry)
    assert helper["REFRACT_MOVE_UV"] == "/bin/uv"


@pytest.mark.parametrize("reply", [(1, "refract 2.6.0\n"), (0, "refract 2.5.0\n"), (0, "refract 12.6.0\n"), (0, "")])
def test_update_keeps_the_uv_install_when_the_binary_does_not_run(
    move: Move, reply: tuple[int, str], capsys: pytest.CaptureFixture[str]
) -> None:
    move.version_reply = reply
    assert _run_cli(["update"]) == 1
    assert move.names() == ["script", "version"]
    assert "The Python server stays installed." in capsys.readouterr().out


def test_update_keeps_the_uv_install_when_the_script_fails(move: Move, capsys: pytest.CaptureFixture[str]) -> None:
    move.script_code = 1
    assert _run_cli(["update"]) == 1
    assert move.names() == ["script"]
    assert "the install script failed" in capsys.readouterr().out


@pytest.mark.parametrize("script", [URLError("offline"), b"x" * (updater.MAX_SCRIPT_BYTES + 1)], ids=["offline", "oversized"])
def test_update_runs_nothing_without_the_script(move: Move, script: bytes | Exception) -> None:
    move.script = script
    assert _run_cli(["update"]) == 1
    assert move.calls == []


def test_update_does_not_move_while_the_daemon_runs(move: Move, capsys: pytest.CaptureFixture[str]) -> None:
    move.monkeypatch.setattr(updater, "_daemon_running", lambda: True)
    assert _run_cli(["update"]) == 1
    assert move.calls == []
    assert move.requests == [updater.RELEASE_URL]
    assert "refract stop" in capsys.readouterr().out


def test_update_does_not_move_to_an_older_release(
    move: Move, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(updater.metadata, "version", lambda _name: "2.7.0")
    assert _run_cli(["update"]) == 0
    assert move.calls == []
    assert capsys.readouterr().out.splitlines()[1:] == EXPECTED_COMMANDS


def test_update_names_the_uninstall_command_without_uv(move: Move, capsys: pytest.CaptureFixture[str]) -> None:
    move.monkeypatch.setattr(updater.shutil, "which", lambda _name: None)
    assert _run_cli(["update"]) == 1
    assert move.names() == ["script", "version"]
    assert "uv tool uninstall refract" in capsys.readouterr().out


def test_update_names_the_login_service_that_starts_python(move: Move, capsys: pytest.CaptureFixture[str]) -> None:
    move.monkeypatch.setattr(updater, "_service_installed", lambda: True)
    assert _run_cli(["update"]) == 0
    assert "refract service install" in capsys.readouterr().out


# --- install scripts ----------------------------------------------------

REPOSITORY = Path(__file__).resolve().parents[2]


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: Any) -> None:
        return None


class FakeRelease:
    """A local HTTP server with one release asset. A program that prints its version stands for the binary."""

    def __init__(self, folder: Path, url: str) -> None:
        self.url = url
        if os.name == "nt":
            program = Path(os.environ["SYSTEMROOT"]) / "System32" / "curl.exe"
            reply = subprocess.run([program, "--version"], capture_output=True, text=True, check=True).stdout
            found = re.search(r"\d+\.\d+\.\d+", reply)
            assert found, reply
            self.version = found[0]
            self.asset = folder / f"refract-{self.version}-x86_64-pc-windows-msvc.zip"
            with zipfile.ZipFile(self.asset, "w") as archive:
                archive.write(program, "refract.exe")
        else:
            self.version = "9.8.7"
            system, machine = os.uname().sysname, os.uname().machine
            arch = "aarch64" if machine in ("arm64", "aarch64") else "x86_64"
            vendor = "apple-darwin" if system == "Darwin" else "unknown-linux-gnu"
            self.asset = folder / f"refract-{self.version}-{arch}-{vendor}.tar.gz"
            program = folder / "refract"
            program.write_text("#!/bin/sh\necho refract 9.8.7\n", encoding="utf-8")
            program.chmod(0o755)
            with tarfile.open(self.asset, "w:gz") as archive:
                archive.add(program, "refract")
        digest = hashlib.sha256(self.asset.read_bytes()).hexdigest()
        self.checksum = self.asset.with_name(self.asset.name + ".sha256")
        self.checksum.write_text(f"{digest}  {self.asset.name}\n", encoding="utf-8")


@pytest.fixture
def fake_release(tmp_path: Path) -> Iterator[FakeRelease]:
    folder = tmp_path / "release"
    folder.mkdir()
    server = http.server.ThreadingHTTPServer(
        ("127.0.0.1", 0), functools.partial(_QuietHandler, directory=str(folder))
    )
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield FakeRelease(folder, f"http://127.0.0.1:{server.server_address[1]}")
    finally:
        server.shutdown()
        server.server_close()


def _install(release: FakeRelease, directory: Path, **extra: str) -> subprocess.CompletedProcess[str]:
    script = REPOSITORY / "scripts" / updater._SCRIPT_NAME
    argv = [*updater._POWERSHELL, "-File", str(script)] if os.name == "nt" else ["sh", str(script)]
    env = updater._child_env(
        REFRACT_VERSION=release.version,
        REFRACT_DOWNLOAD_URL=release.url,
        REFRACT_INSTALL_DIR=str(directory),
        **{"REFRACT_NO_MODIFY_PATH": "1", "HOME": str(directory.parent), "SHELL": "/bin/sh", **extra},
    )
    return subprocess.run(argv, env=env, capture_output=True, text=True, errors="replace", timeout=120, check=False)


def test_install_script_installs_the_release_binary(fake_release: FakeRelease, tmp_path: Path) -> None:
    directory = tmp_path / "home" / "bin"
    reply = _install(fake_release, directory)
    assert reply.returncode == 0, reply.stdout + reply.stderr
    binary = directory / updater._BINARY_NAME
    version = subprocess.run([str(binary), "--version"], capture_output=True, text=True, check=True).stdout
    assert fake_release.version in version
    assert f"Add {directory} to your PATH." in reply.stdout
    assert [path.name for path in directory.iterdir()] == [binary.name]


@pytest.mark.parametrize("broken", ["checksum", "missing"])
def test_install_script_keeps_the_old_binary_on_a_bad_download(
    fake_release: FakeRelease, tmp_path: Path, broken: str
) -> None:
    directory = tmp_path / "home" / "bin"
    directory.mkdir(parents=True)
    binary = directory / updater._BINARY_NAME
    binary.write_bytes(b"old")
    if broken == "checksum":
        fake_release.checksum.write_text(f"{'0' * 64}  {fake_release.asset.name}\n", encoding="utf-8")
    else:
        fake_release.asset.unlink()
    reply = _install(fake_release, directory)
    assert reply.returncode != 0
    assert ("SHA-256" if broken == "checksum" else "cannot download") in reply.stdout + reply.stderr
    assert binary.read_bytes() == b"old"


@pytest.mark.skipif(os.name == "nt", reason="the Windows script writes the registry of the user")
def test_install_script_adds_the_directory_to_the_profile_once(fake_release: FakeRelease, tmp_path: Path) -> None:
    directory = tmp_path / "home" / "bin"
    for _ in range(2):
        assert _install(fake_release, directory, REFRACT_NO_MODIFY_PATH="0").returncode == 0
    profile = (tmp_path / "home" / ".profile").read_text(encoding="utf-8")
    assert profile.count(f'export PATH="{directory}:$PATH"') == 1
