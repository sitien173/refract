"""Snapshots of `refract doctor` and `refract status`."""

from __future__ import annotations

from contextlib import nullcontext
from pathlib import Path
from urllib.error import URLError

import pytest

from refract import cli

CONFIG = """\
schema_version = 4

[daemon]
default_profile = "balanced"
port = 9911

[[targets]]
id = "primary"
backend = "codex"

[[targets]]
id = "other"
backend = "claude"

[profiles.balanced]
worker = "primary"
"""

DOCTOR = """\
{
  "home": "HOME",
  "home_writable": true,
  "logging": {
    "level": "INFO",
    "file": "HOME/refract.log"
  },
  "targets": {
    "primary": {
      "backend": "codex",
      "executable": "PRIMARY"
    },
    "other": {
      "backend": "claude",
      "executable": "OTHER"
    }
  },
  "profile_issues": []
}
"""


@pytest.fixture
def home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    path = tmp_path / "refract"
    path.mkdir()
    (path / "config.toml").write_text(CONFIG, encoding="utf-8")
    monkeypatch.setenv("REFRACT_HOME", str(path))
    return path


def run(argv: list[str]) -> int | str | None:
    with pytest.raises(SystemExit) as raised:
        cli.main(argv)
    return raised.value.code


@pytest.mark.parametrize(
    ("found", "code", "primary", "other"),
    [(True, 0, "/bin/codex", "/bin/claude"), (False, 1, "", "")],
    ids=["all-found", "none-found"],
)
def test_doctor_output_matches_the_snapshot(
    home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    found: bool,
    code: int,
    primary: str,
    other: str,
) -> None:
    monkeypatch.setattr(cli.shutil, "which", lambda name: f"/bin/{name}" if found else None)
    assert run(["doctor"]) == code
    expected = (
        DOCTOR.replace("HOME", home.as_posix()).replace("PRIMARY", primary).replace("OTHER", other)
    )
    assert capsys.readouterr().out == expected


def test_status_output_matches_the_snapshot(
    home: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    def refused(*_args: object, **_kwargs: object) -> None:
        raise URLError("refused")

    monkeypatch.setattr(cli, "urlopen", refused)
    assert run(["status"]) == 1
    assert (
        capsys.readouterr().out
        == '{"running": false, "url": "http://127.0.0.1:9911", "pid": null}\n'
    )


def _remote_config(home: Path, host: str) -> None:
    text = CONFIG.replace("port = 9911", f'port = 9911\nhost = "{host}"\nremote_access = true')
    (home / "config.toml").write_text(text, encoding="utf-8")


@pytest.mark.parametrize(
    ("host", "daemon_host", "url"),
    [("0.0.0.0", "127.0.0.1", "http://127.0.0.1:9911"), ("::", "::1", "http://[::1]:9911")],
)
def test_status_connects_to_loopback_for_wildcard_bind_host(
    home: Path, monkeypatch: pytest.MonkeyPatch, host: str, daemon_host: str, url: str
) -> None:
    from refract import daemon_control

    _remote_config(home, host)
    seen: list[str] = []

    def answer(target: str, **_kwargs: object) -> nullcontext[None]:
        seen.append(target)
        return nullcontext()

    monkeypatch.setattr(cli, "urlopen", answer)
    monkeypatch.setattr(daemon_control, "read_daemon_file", lambda: ("t", daemon_host, 9911, 42))
    payload, code = cli.status_report(cli.load_config())
    assert (payload, code) == ({"running": True, "url": url, "pid": 42}, 0)
    assert seen == [f"{url}/mcp"]


def test_stats_connects_to_loopback_for_wildcard_bind_host(
    home: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    _remote_config(home, "0.0.0.0")
    seen: list[str] = []

    def refused(target: str, **_kwargs: object) -> None:
        seen.append(target)
        raise URLError("refused")

    monkeypatch.setattr(cli, "urlopen", refused)
    assert run(["stats"]) == 1
    assert len(seen) == 1
    assert seen[0].startswith("http://127.0.0.1:9911/dashboard/api/stats?days=")
    assert capsys.readouterr().err == "Refract daemon is not running.\n"
