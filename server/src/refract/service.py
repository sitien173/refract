"""Install the Refract daemon as a per-user service that starts at login.

Linux uses a systemd user unit, macOS a launchd agent, and Windows a value under the
HKCU Run registry key. Each runs `python -m refract serve` as the current user. A
service manager does not read the shell profile that puts worker CLIs on PATH, so the
systemd unit and the launchd agent keep the PATH and REFRACT_HOME of the install shell.
"""

from __future__ import annotations

import os
import plistlib
import shutil
import subprocess
import sys
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

from refract.config import refract_home
from refract.logging_setup import get_logger

log = get_logger("service")

UNIT_NAME = "refract.service"
LAUNCHD_LABEL = "dev.refract.daemon"
RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
RUN_VALUE = "Refract"
SERVICE_LOG = "service.log"
COMMAND_TIMEOUT_S = 30.0
PASSED_ENV = ("PATH", "REFRACT_HOME")
_ERROR_TAIL = 400

Runner = Callable[[Sequence[str]], tuple[int, str]]
Output = Callable[[str], object]


class ServiceError(Exception):
    """The platform has no supported service manager, or a manager command failed."""


@dataclass(slots=True, frozen=True)
class Command:
    argv: tuple[str, ...]
    check: bool = True


@dataclass(slots=True, frozen=True)
class ServiceSpec:
    """Where the service definition goes, what it holds, and the manager commands around it.

    `register` runs after the definition is written, `unregister` before it is removed, and
    `cleanup` after it is removed. For `registry`, `content` is the Run command line.
    """

    manager: str
    location: str
    content: str
    register: tuple[Command, ...] = ()
    unregister: tuple[Command, ...] = ()
    cleanup: tuple[Command, ...] = ()


def platform_name() -> str:
    return sys.platform


def _current_uid() -> int:
    if sys.platform == "win32":
        return 0
    return os.getuid()


def serve_argv(executable: str | None = None, system: str | None = None) -> list[str]:
    """The service command. On Windows, pythonw.exe runs it without a console window."""
    python = Path(executable or sys.executable)
    if (system or platform_name()) == "win32":
        windowless = python.with_name("pythonw.exe")
        if windowless.is_file():
            python = windowless
    return [str(python), "-m", "refract", "serve"]


def service_env(environ: Mapping[str, str] | None = None) -> dict[str, str]:
    source = os.environ if environ is None else environ
    return {name: source[name] for name in PASSED_ENV if source.get(name)}


def build_spec(
    system: str | None = None,
    *,
    argv: Sequence[str] | None = None,
    env: Mapping[str, str] | None = None,
    user_home: Path | None = None,
    state_home: Path | None = None,
    config_home: Path | None = None,
    uid: int | None = None,
) -> ServiceSpec:
    """The service definition for this platform, or ServiceError when none is supported."""
    system = system or platform_name()
    argv = list(argv) if argv is not None else serve_argv(system=system)
    env = dict(env) if env is not None else service_env()
    user_home = user_home or Path.home()
    if system == "win32":
        return ServiceSpec("registry", f"HKCU\\{RUN_KEY}\\{RUN_VALUE}", subprocess.list2cmdline(argv))
    if system == "darwin":
        return _launchd_spec(
            argv, env, user_home, state_home or refract_home(), _current_uid() if uid is None else uid,
        )
    if system.startswith("linux"):
        if config_home is None:
            xdg = os.environ.get("XDG_CONFIG_HOME", "").strip()
            config_home = Path(xdg) if xdg else user_home / ".config"
        return _systemd_spec(argv, env, config_home)
    raise ServiceError(f"Refract has no service support for platform {system!r}.")


def _systemd_quote(value: str, *, exec_line: bool) -> str:
    escaped = value.replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%")
    if exec_line:
        escaped = escaped.replace("$", "$$")
    return f'"{escaped}"'


def _systemd_spec(argv: Sequence[str], env: Mapping[str, str], config_home: Path) -> ServiceSpec:
    lines = [
        "[Unit]",
        "Description=Refract daemon",
        "StartLimitIntervalSec=60",
        "StartLimitBurst=3",
        "",
        "[Service]",
        "Type=simple",
        "ExecStart=" + " ".join(_systemd_quote(arg, exec_line=True) for arg in argv),
        *(f"Environment={_systemd_quote(f'{name}={value}', exec_line=False)}" for name, value in env.items()),
        "Restart=on-failure",
        "RestartSec=5",
        "",
        "[Install]",
        "WantedBy=default.target",
        "",
    ]
    systemctl = ("systemctl", "--user")
    return ServiceSpec(
        "systemd",
        str(config_home / "systemd" / "user" / UNIT_NAME),
        "\n".join(lines),
        register=(Command((*systemctl, "daemon-reload")), Command((*systemctl, "enable", UNIT_NAME))),
        unregister=(Command((*systemctl, "disable", UNIT_NAME)),),
        cleanup=(Command((*systemctl, "daemon-reload")),),
    )


def _launchd_spec(
    argv: Sequence[str], env: Mapping[str, str], user_home: Path, state_home: Path, uid: int,
) -> ServiceSpec:
    log_path = str(state_home / SERVICE_LOG)
    agent: dict[str, object] = {
        "Label": LAUNCHD_LABEL,
        "ProgramArguments": list(argv),
        "RunAtLoad": True,
        # Restart after a crash, but not after `refract stop`, which exits 0.
        "KeepAlive": {"SuccessfulExit": False},
        "ThrottleInterval": 30,
        "StandardOutPath": log_path,
        "StandardErrorPath": log_path,
    }
    if env:
        agent["EnvironmentVariables"] = dict(env)
    # launchd loads every agent in ~/Library/LaunchAgents at login, so register needs no command.
    return ServiceSpec(
        "launchd",
        str(user_home / "Library" / "LaunchAgents" / f"{LAUNCHD_LABEL}.plist"),
        plistlib.dumps(agent).decode("utf-8"),
        unregister=(Command(("launchctl", "bootout", f"gui/{uid}/{LAUNCHD_LABEL}"), check=False),),
    )


def run_command(argv: Sequence[str]) -> tuple[int, str]:
    executable = shutil.which(argv[0])
    if executable is None:
        raise ServiceError(f"{argv[0]} is not on PATH.")
    try:
        result = subprocess.run(
            [executable, *argv[1:]],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=False,
            shell=False,
            timeout=COMMAND_TIMEOUT_S,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ServiceError(f"{' '.join(argv)} failed: {exc}") from exc
    return result.returncode, (result.stderr or result.stdout or "").strip()


def _run_all(commands: Sequence[Command], runner: Runner) -> None:
    for command in commands:
        code, text = runner(command.argv)
        if code != 0 and command.check:
            detail = f": {text[-_ERROR_TAIL:]}" if text else ""
            raise ServiceError(f"{' '.join(command.argv)} exited with {code}{detail}")


def _registry_read() -> str | None:
    if sys.platform != "win32":
        return None
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY) as key:
            value, _kind = winreg.QueryValueEx(key, RUN_VALUE)
    except OSError:
        return None
    return value if isinstance(value, str) else None


def _registry_write(command_line: str) -> None:
    if sys.platform != "win32":
        raise ServiceError("The Run registry key exists only on Windows.")
    import winreg

    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, RUN_KEY) as key:
        winreg.SetValueEx(key, RUN_VALUE, 0, winreg.REG_SZ, command_line)


def _registry_delete() -> None:
    if sys.platform != "win32":
        return
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE) as key:
            winreg.DeleteValue(key, RUN_VALUE)
    except FileNotFoundError:
        return


def installed_content(spec: ServiceSpec) -> str | None:
    """The definition that is installed now, or None."""
    if spec.manager == "registry":
        return _registry_read()
    try:
        return Path(spec.location).read_text(encoding="utf-8")
    except OSError:
        return None


def is_installed(spec: ServiceSpec) -> bool:
    return installed_content(spec) is not None


def install(spec: ServiceSpec, runner: Runner = run_command) -> None:
    """Write the definition and register it for login. Removes it again when registration fails."""
    if spec.manager == "registry":
        try:
            _registry_write(spec.content)
        except OSError as exc:
            raise ServiceError(f"Cannot write the Run registry value: {exc}") from exc
        return
    path = Path(spec.location)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(spec.content, encoding="utf-8")
    try:
        _run_all(spec.register, runner)
    except ServiceError:
        path.unlink(missing_ok=True)
        raise


def uninstall(spec: ServiceSpec, runner: Runner = run_command) -> None:
    if spec.manager == "registry":
        try:
            _registry_delete()
        except OSError as exc:
            raise ServiceError(f"Cannot remove the Run registry value: {exc}") from exc
        return
    _run_all(spec.unregister, runner)
    Path(spec.location).unlink(missing_ok=True)
    _run_all(spec.cleanup, runner)


def start_installed(
    spec: ServiceSpec | None = None, runner: Runner = run_command, uid: int | None = None,
) -> bool:
    """Start the daemon through its service manager. False when no manager owns the daemon.

    Call this only while the daemon is stopped. On macOS it reloads the agent first, so a
    changed definition takes effect and a crash-loop throttle is cleared.
    """
    if spec is None:
        try:
            spec = build_spec()
        except ServiceError:
            return False
    if spec.manager == "registry" or not is_installed(spec):
        return False
    if spec.manager == "systemd":
        _run_all((Command(("systemctl", "--user", "start", UNIT_NAME)),), runner)
        return True
    domain = f"gui/{_current_uid() if uid is None else uid}"
    _run_all(
        (
            Command(("launchctl", "bootout", f"{domain}/{LAUNCHD_LABEL}"), check=False),
            Command(("launchctl", "bootstrap", domain, spec.location)),
        ),
        runner,
    )
    return True


def _print_plan(action: str, spec: ServiceSpec, out: Output) -> None:
    out(f"Would {action} the {spec.manager} service at {spec.location}.")
    if action == "install":
        out(spec.content.rstrip("\n"))
        commands = spec.register
    else:
        commands = (*spec.unregister, *spec.cleanup)
    for command in commands:
        out("$ " + subprocess.list2cmdline(command.argv))


def run(
    action: str,
    *,
    out: Output,
    dry_run: bool = False,
    force: bool = False,
    daemon_running: Callable[[], bool],
    start: Callable[[], bool],
    stop: Callable[[bool], bool],
    spec: ServiceSpec | None = None,
    runner: Runner = run_command,
) -> int:
    """Run `refract service install|uninstall|status` and return the exit code."""
    try:
        spec = spec or build_spec()
    except ServiceError as exc:
        out(f"Failed: {exc}")
        return 1
    if action == "status":
        content = installed_content(spec)
        out(f"Manager: {spec.manager}")
        out(f"Location: {spec.location}")
        if content is None:
            out("Installed: no")
            return 1
        out("Installed: yes" if content == spec.content else "Installed: yes, with a different definition")
        return 0
    if dry_run:
        _print_plan(action, spec, out)
        return 0
    if action == "install":
        return _install(spec, out, daemon_running, start, runner)
    if not is_installed(spec):
        out("The Refract service is not installed.")
        return 0
    # Stop through the daemon first, so running jobs get the same protection as `refract stop`.
    if not stop(force):
        out("Failed: the service stays installed because the daemon did not stop.")
        return 1
    try:
        uninstall(spec, runner)
    except ServiceError as exc:
        out(f"Failed: {exc}")
        return 1
    out(f"Removed the Refract service from {spec.location}.")
    return 0


def _install(
    spec: ServiceSpec, out: Output, daemon_running: Callable[[], bool], start: Callable[[], bool], runner: Runner,
) -> int:
    try:
        install(spec, runner)
    except ServiceError as exc:
        out(f"Failed: {exc}")
        return 1
    log.info("Installed service", extra={"event": "service.installed", "manager": spec.manager})
    out(f"Installed the Refract service at {spec.location}. It starts the daemon at login.")
    if spec.manager == "registry" and os.environ.get("REFRACT_HOME"):
        out("The Windows service reads the user environment. Set REFRACT_HOME there with setx.")
    if daemon_running():
        out("The daemon already runs outside the service. Run `refract restart` to run it under the service.")
        return 0
    return 0 if start() else 1


__all__ = [
    "Command",
    "ServiceError",
    "ServiceSpec",
    "build_spec",
    "install",
    "installed_content",
    "is_installed",
    "run",
    "serve_argv",
    "start_installed",
    "uninstall",
]
