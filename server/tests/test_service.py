from __future__ import annotations

import plistlib
from collections.abc import Sequence
from pathlib import Path

import pytest

from refract import cli, daemon_control, service
from refract.service import Command, ServiceError, ServiceSpec

ARGV = ["/opt/refract venv/bin/python", "-m", "refract", "serve"]
ENV = {"PATH": "/home/me/.local/bin:/usr/bin", "REFRACT_HOME": "/home/me/.refract"}


class FakeRunner:
    def __init__(self, failing: Sequence[str] = ()) -> None:
        self.calls: list[tuple[str, ...]] = []
        self.failing = tuple(failing)

    def __call__(self, argv: Sequence[str]) -> tuple[int, str]:
        self.calls.append(tuple(argv))
        joined = " ".join(argv)
        return (1, "Failed to connect to bus") if any(part in joined for part in self.failing) else (0, "")


def systemd_spec(tmp_path: Path) -> ServiceSpec:
    return service.build_spec("linux", argv=ARGV, env=ENV, user_home=tmp_path, config_home=tmp_path / "config")


def launchd_spec(tmp_path: Path) -> ServiceSpec:
    return service.build_spec(
        "darwin", argv=ARGV, env=ENV, user_home=tmp_path, state_home=tmp_path / ".refract", uid=501,
    )


def run_service(action: str, spec: ServiceSpec, runner: FakeRunner, **overrides: object) -> tuple[int, list[str], dict]:
    lines: list[str] = []
    calls: dict[str, list[object]] = {"start": [], "stop": []}
    options: dict[str, object] = {
        "out": lines.append,
        "daemon_running": lambda: False,
        "start": lambda: calls["start"].append(True) or True,
        "stop": lambda force: calls["stop"].append(force) or True,
        "spec": spec,
        "runner": runner,
    }
    options.update(overrides)
    code = service.run(action, **options)  # type: ignore[arg-type]
    return code, lines, calls


def test_systemd_unit_runs_serve_with_install_shell_path_and_restarts_on_failure(tmp_path: Path) -> None:
    spec = systemd_spec(tmp_path)

    assert spec.location == str(tmp_path / "config" / "systemd" / "user" / "refract.service")
    lines = spec.content.splitlines()
    assert 'ExecStart="/opt/refract venv/bin/python" "-m" "refract" "serve"' in lines
    assert 'Environment="PATH=/home/me/.local/bin:/usr/bin"' in lines
    assert 'Environment="REFRACT_HOME=/home/me/.refract"' in lines
    assert "Restart=on-failure" in lines
    assert "WantedBy=default.target" in lines
    assert [command.argv for command in spec.register] == [
        ("systemctl", "--user", "daemon-reload"),
        ("systemctl", "--user", "enable", "refract.service"),
    ]


def test_systemd_unit_escapes_specifiers_quotes_and_variables(tmp_path: Path) -> None:
    spec = service.build_spec(
        "linux", argv=['/p/50%/"q"/$x', "serve"], env={"PATH": "/a%b"}, user_home=tmp_path, config_home=tmp_path,
    )

    assert 'ExecStart="/p/50%%/\\"q\\"/$$x" "serve"' in spec.content.splitlines()
    assert 'Environment="PATH=/a%%b"' in spec.content.splitlines()


def test_systemd_unit_path_follows_xdg_config_home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path / "xdg"))

    spec = service.build_spec("linux", argv=ARGV, env={}, user_home=tmp_path)

    assert spec.location == str(tmp_path / "xdg" / "systemd" / "user" / "refract.service")
    assert "Environment=" not in spec.content


def test_launchd_agent_runs_at_load_and_restarts_only_after_a_crash(tmp_path: Path) -> None:
    spec = launchd_spec(tmp_path)

    assert spec.location == str(tmp_path / "Library" / "LaunchAgents" / "dev.refract.daemon.plist")
    agent = plistlib.loads(spec.content.encode("utf-8"))
    assert agent["Label"] == "dev.refract.daemon"
    assert agent["ProgramArguments"] == ARGV
    assert agent["RunAtLoad"] is True
    assert agent["KeepAlive"] == {"SuccessfulExit": False}
    assert agent["EnvironmentVariables"] == ENV
    assert agent["StandardErrorPath"] == str(tmp_path / ".refract" / "service.log")
    assert spec.register == ()
    assert spec.unregister == (Command(("launchctl", "bootout", "gui/501/dev.refract.daemon"), check=False),)


def test_windows_service_is_a_run_registry_value_with_a_quoted_command_line() -> None:
    spec = service.build_spec("win32", argv=[r"C:\Program Files\refract\pythonw.exe", "-m", "refract", "serve"], env={})

    assert spec.manager == "registry"
    assert spec.location == r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Refract"
    assert spec.content == r'"C:\Program Files\refract\pythonw.exe" -m refract serve'


def test_serve_argv_prefers_pythonw_on_windows(tmp_path: Path) -> None:
    python = tmp_path / "python.exe"
    python.write_text("")
    (tmp_path / "pythonw.exe").write_text("")

    assert service.serve_argv(str(python), "win32") == [str(tmp_path / "pythonw.exe"), "-m", "refract", "serve"]
    assert service.serve_argv(str(python), "linux") == [str(python), "-m", "refract", "serve"]


def test_service_env_passes_only_path_and_refract_home() -> None:
    environ = {"PATH": "/bin", "REFRACT_HOME": "", "REFRACT_TELEGRAM_BOT_TOKEN": "secret", "HOME": "/h"}

    assert service.service_env(environ) == {"PATH": "/bin"}


def test_unsupported_platform_raises() -> None:
    with pytest.raises(ServiceError, match="no service support"):
        service.build_spec("aix", argv=ARGV, env={})


def test_install_writes_unit_registers_it_and_starts_the_daemon(tmp_path: Path) -> None:
    spec = systemd_spec(tmp_path)
    runner = FakeRunner()

    code, lines, calls = run_service("install", spec, runner)

    assert code == 0
    assert Path(spec.location).read_text(encoding="utf-8") == spec.content
    assert runner.calls == [command.argv for command in spec.register]
    assert calls["start"] == [True]
    assert lines[0].startswith("Installed the Refract service at ")


def test_install_does_not_start_a_second_daemon(tmp_path: Path) -> None:
    code, lines, calls = run_service("install", systemd_spec(tmp_path), FakeRunner(), daemon_running=lambda: True)

    assert code == 0
    assert calls["start"] == []
    assert lines[-1] == "The daemon already runs outside the service. Run `refract restart` to run it under the service."


def test_install_removes_the_unit_when_registration_fails(tmp_path: Path) -> None:
    spec = systemd_spec(tmp_path)

    code, lines, calls = run_service("install", spec, FakeRunner(failing=["daemon-reload"]))

    assert code == 1
    assert not Path(spec.location).exists()
    assert calls["start"] == []
    assert lines == ["Failed: systemctl --user daemon-reload exited with 1: Failed to connect to bus"]


def test_install_dry_run_prints_the_plan_and_changes_nothing(tmp_path: Path) -> None:
    spec = systemd_spec(tmp_path)
    runner = FakeRunner()

    code, lines, calls = run_service("install", spec, runner, dry_run=True)

    assert code == 0
    assert not Path(spec.location).exists()
    assert runner.calls == []
    assert calls == {"start": [], "stop": []}
    assert lines[0] == f"Would install the systemd service at {spec.location}."
    assert "$ systemctl --user enable refract.service" in lines


def test_uninstall_stops_the_daemon_then_removes_the_unit(tmp_path: Path) -> None:
    spec = systemd_spec(tmp_path)
    Path(spec.location).parent.mkdir(parents=True)
    Path(spec.location).write_text(spec.content, encoding="utf-8")
    runner = FakeRunner()

    code, lines, calls = run_service("uninstall", spec, runner, force=True)

    assert code == 0
    assert calls["stop"] == [True]
    assert not Path(spec.location).exists()
    assert runner.calls == [
        ("systemctl", "--user", "disable", "refract.service"),
        ("systemctl", "--user", "daemon-reload"),
    ]
    assert lines == [f"Removed the Refract service from {spec.location}."]


def test_uninstall_keeps_the_service_when_the_daemon_refuses_to_stop(tmp_path: Path) -> None:
    spec = systemd_spec(tmp_path)
    Path(spec.location).parent.mkdir(parents=True)
    Path(spec.location).write_text(spec.content, encoding="utf-8")
    runner = FakeRunner()

    code, lines, _calls = run_service("uninstall", spec, runner, stop=lambda force: False)

    assert code == 1
    assert Path(spec.location).exists()
    assert runner.calls == []
    assert lines == ["Failed: the service stays installed because the daemon did not stop."]


def test_uninstall_without_a_service_does_nothing(tmp_path: Path) -> None:
    code, lines, calls = run_service("uninstall", systemd_spec(tmp_path), FakeRunner())

    assert code == 0
    assert calls["stop"] == []
    assert lines == ["The Refract service is not installed."]


@pytest.mark.parametrize(
    ("content", "code", "last"),
    [(None, 1, "Installed: no"), ("same", 0, "Installed: yes"), ("old", 0, "Installed: yes, with a different definition")],
    ids=["missing", "current", "changed"],
)
def test_status_reports_the_installed_definition(tmp_path: Path, content: str | None, code: int, last: str) -> None:
    spec = systemd_spec(tmp_path)
    if content is not None:
        Path(spec.location).parent.mkdir(parents=True)
        Path(spec.location).write_text(spec.content if content == "same" else "old", encoding="utf-8")

    result, lines, _calls = run_service("status", spec, FakeRunner())

    assert result == code
    assert lines == ["Manager: systemd", f"Location: {spec.location}", last]


def test_registry_install_and_uninstall_use_the_run_value(monkeypatch: pytest.MonkeyPatch) -> None:
    store: dict[str, str] = {}
    monkeypatch.setattr(service, "_registry_read", lambda: store.get("Refract"))
    monkeypatch.setattr(service, "_registry_write", lambda value: store.__setitem__("Refract", value))
    monkeypatch.setattr(service, "_registry_delete", lambda: store.pop("Refract", None))
    spec = service.build_spec("win32", argv=["pythonw.exe", "-m", "refract", "serve"], env={})

    code, _lines, calls = run_service("install", spec, FakeRunner())
    assert code == 0
    assert store == {"Refract": "pythonw.exe -m refract serve"}
    assert calls["start"] == [True]
    assert service.start_installed(spec, FakeRunner()) is False

    code, _lines, calls = run_service("uninstall", spec, FakeRunner())
    assert code == 0
    assert store == {}
    assert calls["stop"] == [False]


def test_start_installed_starts_the_systemd_unit(tmp_path: Path) -> None:
    spec = systemd_spec(tmp_path)
    runner = FakeRunner()
    assert service.start_installed(spec, runner) is False

    Path(spec.location).parent.mkdir(parents=True)
    Path(spec.location).write_text(spec.content, encoding="utf-8")

    assert service.start_installed(spec, runner) is True
    assert runner.calls == [("systemctl", "--user", "start", "refract.service")]


def test_start_installed_reloads_the_launchd_agent(tmp_path: Path) -> None:
    spec = launchd_spec(tmp_path)
    Path(spec.location).parent.mkdir(parents=True)
    Path(spec.location).write_text(spec.content, encoding="utf-8")
    runner = FakeRunner(failing=["bootout"])

    assert service.start_installed(spec, runner, uid=501) is True
    assert runner.calls == [
        ("launchctl", "bootout", "gui/501/dev.refract.daemon"),
        ("launchctl", "bootstrap", "gui/501", spec.location),
    ]


def test_start_daemon_uses_the_service_and_skips_the_detached_spawn(monkeypatch: pytest.MonkeyPatch) -> None:
    spawned: list[bool] = []
    monkeypatch.setattr(service, "start_installed", lambda: True)
    monkeypatch.setattr(daemon_control, "spawn_serve", lambda: spawned.append(True))
    monkeypatch.setattr(daemon_control, "configured_endpoint", lambda: ("127.0.0.1", 9911))
    monkeypatch.setattr(daemon_control, "wait_until_answers", lambda *args: True)
    lines: list[str] = []

    assert cli.start_daemon(lines.append) is True
    assert spawned == []
    assert lines == ["Started the Refract daemon."]


def test_start_daemon_falls_back_to_a_detached_spawn_when_the_service_fails(monkeypatch: pytest.MonkeyPatch) -> None:
    spawned: list[bool] = []

    def failing_start() -> bool:
        raise ServiceError("systemctl --user start refract.service exited with 1")

    monkeypatch.setattr(service, "start_installed", failing_start)
    monkeypatch.setattr(daemon_control, "spawn_serve", lambda: spawned.append(True))
    monkeypatch.setattr(daemon_control, "configured_endpoint", lambda: ("127.0.0.1", 9911))
    monkeypatch.setattr(daemon_control, "wait_until_answers", lambda *args: True)

    assert cli.start_daemon(lambda line: None) is True
    assert spawned == [True]


def test_service_cli_dry_run_prints_the_definition(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setattr(service, "platform_name", lambda: "linux")
    monkeypatch.setattr(service.Path, "home", classmethod(lambda cls: tmp_path))
    monkeypatch.delenv("XDG_CONFIG_HOME", raising=False)

    with pytest.raises(SystemExit) as raised:
        cli.main(["service", "install", "--dry-run"])

    assert raised.value.code == 0
    out = capsys.readouterr().out
    assert "Would install the systemd service at " in out
    assert '"-m" "refract" "serve"' in out
    assert not (tmp_path / ".config").exists()
