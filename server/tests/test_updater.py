"""Updater version-check, cache, and CLI tests. Every path stays under tmp_path."""

from __future__ import annotations

import http.client
import json
import os
import tempfile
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


EXPECTED_COMMANDS = [
    'server: uv tool install --force "refract @ git+https://github.com/sitien173/refract#subdirectory=server"',
    "claude: claude plugin marketplace update refract && claude plugin update refract@refract",
    "codex: codex plugin marketplace upgrade && codex plugin add refract@refract",
    "agy: agy plugin install https://github.com/sitien173/refract",
    "agy-ide: refract uninstall -p agy-ide && refract install -p agy-ide",
    "pi: pi update https://github.com/sitien173/refract",
]


def _run_cli(argv: list[str]) -> int:
    with pytest.raises(SystemExit) as exc_info:
        cli.main(argv)
    assert isinstance(exc_info.value.code, int)
    return exc_info.value.code


def test_update_prints_status_line_and_six_commands(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    seen = release(monkeypatch, {"tag_name": "v2.6.0"})
    code = _run_cli(["update"])
    assert code == 0
    assert len(seen) == 1
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 7
    assert "2.6.0" in lines[0]
    assert lines[1:] == EXPECTED_COMMANDS
    cache = json.loads((env.refract_home / updater.CACHE_NAME).read_text())
    assert set(cache.keys()) == {"schema", "checked_at", "latest_version", "update_available"}
    assert cache["schema"] == 1
    assert cache["latest_version"] == "2.6.0"
    assert cache["update_available"] is True


def test_update_check_failed_still_prints_six_commands_and_exits_0(
    env: Env, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    release(monkeypatch, exc=URLError("offline"))
    code = _run_cli(["update"])
    assert code == 0
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 7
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
    assert len(lines) == 7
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
