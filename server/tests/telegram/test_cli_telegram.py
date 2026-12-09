"""Tests for the `refract telegram` CLI subcommand."""

from __future__ import annotations

import errno
import json
import logging
import socket
import sys
import threading
import time
import types
import urllib.error
import urllib.request
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any

import pytest

from refract import cli, logging_setup, telegram
from refract.config.models import TelegramConfig
from refract.telegram.bot import TelegramBotError, TelegramForbiddenError

TEST_TOKEN = "123456:CLI-SECRET-BOT-TOKEN"

BASE_CONFIG = """\
schema_version = 4

[daemon]
default_profile = "balanced"
port = 9911

[[targets]]
id = "primary"
backend = "codex"

[profiles.balanced]
worker-implement = "primary"
"""

TELEGRAM_SECTION = """\

[telegram]
user_id = 123456789
public_url = "https://mini.example.com"
port = {port}
"""


def _write_config(home: Path, text: str) -> Path:
    home.mkdir(parents=True, exist_ok=True)
    path = home / "config.toml"
    path.write_text(text, encoding="utf-8")
    return path


def _free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _ipv6_loopback_available() -> bool:
    if not socket.has_ipv6:
        return False
    try:
        with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as sock:
            sock.bind(("::1", 0))
    except OSError:
        return False
    return True


def _free_ipv6_loopback_port() -> int:
    with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as sock:
        sock.bind(("::1", 0))
        return int(sock.getsockname()[1])


def _run_cli(argv: list[str]) -> int | str | None:
    with pytest.raises(SystemExit) as raised:
        cli.main(argv)
    return raised.value.code


@pytest.fixture
def cli_home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[Path]:
    home = tmp_path / "refract"
    home.mkdir()
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.delenv("REFRACT_TELEGRAM_BOT_TOKEN", raising=False)
    try:
        yield home
    finally:
        logging_setup.shutdown()


def _forbid_telegram_and_uvicorn(monkeypatch: pytest.MonkeyPatch) -> None:
    class ForbiddenBot:
        def __init__(self, *_args: Any, **_kwargs: Any) -> None:
            raise AssertionError("TelegramBotClient must not be constructed on startup error")

    class ForbiddenWorker:
        def __init__(self, *_args: Any, **_kwargs: Any) -> None:
            raise AssertionError("AlertWorker must not be constructed on startup error")

    fake_uvicorn = types.ModuleType("uvicorn")

    def forbid_uvicorn(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("uvicorn must not be started on startup error")

    fake_uvicorn.Config = forbid_uvicorn  # type: ignore[attr-defined]
    fake_uvicorn.Server = forbid_uvicorn  # type: ignore[attr-defined]

    monkeypatch.setattr(telegram, "TelegramBotClient", ForbiddenBot)
    monkeypatch.setattr(telegram, "AlertWorker", ForbiddenWorker)
    monkeypatch.setitem(sys.modules, "uvicorn", fake_uvicorn)


@pytest.mark.parametrize(
    "token_value",
    [None, "", "   "],
    ids=["unset", "empty", "whitespace"],
)
def test_telegram_missing_or_empty_token_exits_one_without_telegram_call(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    token_value: str | None,
) -> None:
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=_free_loopback_port()))
    _forbid_telegram_and_uvicorn(monkeypatch)
    if token_value is not None:
        monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", token_value)

    code = _run_cli(["telegram"])

    captured = capsys.readouterr()
    assert code == 1
    assert captured.out == ""
    assert "REFRACT_TELEGRAM_BOT_TOKEN" in captured.err


def test_telegram_config_load_error_uses_report_config_error_and_exits_one(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    bad_config = BASE_CONFIG + """\

[telegram]
user_id = 123456789
public_url = "http://insecure.example.com"
"""
    _write_config(cli_home, bad_config)
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    _forbid_telegram_and_uvicorn(monkeypatch)

    code = _run_cli(["telegram"])

    captured = capsys.readouterr()
    assert code == 1
    assert "Configuration error:" in captured.err
    last_line = captured.err.strip().splitlines()[-1]
    payload = json.loads(last_line)
    assert payload["error"]["code"] == "config_invalid"
    assert TEST_TOKEN not in captured.err


def test_telegram_missing_telegram_table_exits_one_without_telegram_call(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _write_config(cli_home, BASE_CONFIG)
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    _forbid_telegram_and_uvicorn(monkeypatch)

    code = _run_cli(["telegram"])

    captured = capsys.readouterr()
    assert code == 1
    assert "[telegram]" in captured.err
    assert TEST_TOKEN not in captured.err


def test_telegram_port_in_use_exits_one_without_telegram_call(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as occupied:
        occupied.bind(("127.0.0.1", 0))
        occupied.listen(1)
        occupied_port = int(occupied.getsockname()[1])

        _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=occupied_port))
        monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
        _forbid_telegram_and_uvicorn(monkeypatch)

        code = _run_cli(["telegram"])

    captured = capsys.readouterr()
    assert code == 1
    assert str(occupied_port) in captured.err
    if sys.platform != "win32":
        assert "already in use" in captured.err
    assert TEST_TOKEN not in captured.err


def test_telegram_bind_failure_other_than_in_use_reports_the_reason(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    _forbid_telegram_and_uvicorn(monkeypatch)

    class UnassignableSocket:
        def setsockopt(self, *args: Any) -> None:
            pass

        def bind(self, address: tuple[str, int]) -> None:
            raise OSError(errno.EADDRNOTAVAIL, "Cannot assign requested address")

        def close(self) -> None:
            pass

    monkeypatch.setattr(socket, "socket", lambda *args, **kwargs: UnassignableSocket())

    code = _run_cli(["telegram"])

    captured = capsys.readouterr()
    assert code == 1
    assert "Cannot assign requested address" in captured.err
    assert "already in use" not in captured.err
    assert TEST_TOKEN not in captured.err


def _install_fake_runtime(
    monkeypatch: pytest.MonkeyPatch,
    *,
    menu_error: Exception | None = None,
    on_menu: Callable[[], None] | None = None,
    server_run_behavior: str = "ok",
) -> dict[str, Any]:
    recorded: dict[str, Any] = {
        "events": [],
        "bot_tokens": [],
        "menu_calls": [],
        "app_calls": [],
        "worker_configs": [],
        "uvicorn_configs": [],
        "server_sockets": [],
        "server_socket_addresses": [],
    }
    fake_app = object()

    class FakeBot:
        def __init__(self, token: str) -> None:
            recorded["bot_tokens"].append(token)
            recorded["bot"] = self

        def set_chat_menu_button(self, chat_id: int, text: str, url: str) -> dict[str, Any]:
            recorded["events"].append("menu")
            recorded["menu_calls"].append((chat_id, text, url))
            if on_menu is not None:
                on_menu()
            if menu_error is not None:
                raise menu_error
            return {"ok": True, "result": True}

    class FakeWorker:
        def __init__(self, config: TelegramConfig, bot: Any) -> None:
            recorded["worker_configs"].append((config, bot))
            recorded["worker"] = self
            self.started = False
            self.stopped = False

        def start(self) -> None:
            self.started = True
            recorded["events"].append("worker.start")

        def stop(self) -> None:
            self.stopped = True
            recorded["events"].append("worker.stop")

    def fake_create_gateway_app(config: TelegramConfig, token: str) -> object:
        recorded["app_calls"].append((config, token))
        recorded["events"].append("app.create")
        return fake_app

    class FakeUvicornConfig:
        def __init__(self, app: Any, *, host: str, port: int, **kwargs: Any) -> None:
            self.app = app
            self.host = host
            self.port = port
            self.kwargs = kwargs
            recorded["uvicorn_configs"].append((app, host, port, kwargs))

    class FakeUvicornServer:
        def __init__(self, config: FakeUvicornConfig) -> None:
            self.config = config
            self.started = False

        def run(self, sockets: list[socket.socket] | None = None) -> None:
            recorded["events"].append("server.run")
            recorded["server_sockets"].append(sockets)
            if sockets is not None:
                recorded["server_socket_addresses"].append(
                    [sock.getsockname() for sock in sockets]
                )
            if server_run_behavior == "ok":
                self.started = True
                return
            if server_run_behavior == "not_started":
                self.started = False
                return
            if server_run_behavior == "oserror":
                raise OSError("Address already in use")
            if server_run_behavior == "system_exit":
                raise SystemExit(1)
            if server_run_behavior == "interrupt":
                raise KeyboardInterrupt
            raise AssertionError(f"Unknown behavior {server_run_behavior}")

    fake_uvicorn = types.ModuleType("uvicorn")
    fake_uvicorn.Config = FakeUvicornConfig  # type: ignore[attr-defined]
    fake_uvicorn.Server = FakeUvicornServer  # type: ignore[attr-defined]

    monkeypatch.setattr(telegram, "TelegramBotClient", FakeBot)
    monkeypatch.setattr(telegram, "AlertWorker", FakeWorker)
    monkeypatch.setattr(telegram, "create_gateway_app", fake_create_gateway_app)
    monkeypatch.setitem(sys.modules, "uvicorn", fake_uvicorn)
    recorded["fake_app"] = fake_app
    return recorded


def test_telegram_starts_menu_worker_and_uvicorn_on_loopback_and_hides_token(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    caplog: pytest.LogCaptureFixture,
) -> None:
    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    recorded = _install_fake_runtime(monkeypatch)

    with caplog.at_level(logging.DEBUG, logger="refract"):
        code = _run_cli(["telegram"])

    captured = capsys.readouterr()
    assert code == 0
    assert recorded["bot_tokens"] == [TEST_TOKEN]
    assert recorded["menu_calls"] == [(123456789, "Refract", "https://mini.example.com/miniapp/")]
    assert len(recorded["app_calls"]) == 1
    app_config, app_token = recorded["app_calls"][0]
    assert app_config == TelegramConfig(
        user_id=123456789,
        public_url="https://mini.example.com",
        port=port,
    )
    assert app_token == TEST_TOKEN
    assert len(recorded["uvicorn_configs"]) == 1
    uv_app, uv_host, uv_port, _uv_kwargs = recorded["uvicorn_configs"][0]
    assert uv_app is recorded["fake_app"]
    assert uv_host == "127.0.0.1"
    assert uv_port == port
    assert recorded["events"] == ["menu", "app.create", "worker.start", "server.run", "worker.stop"]
    assert recorded["worker"].started is True
    assert recorded["worker"].stopped is True

    logging_setup.shutdown()
    log_file = cli_home / "refract.log"
    file_text = log_file.read_text(encoding="utf-8") if log_file.exists() else ""
    assert "Launching Telegram gateway" in file_text
    assert TEST_TOKEN not in file_text
    assert TEST_TOKEN not in caplog.text
    assert TEST_TOKEN not in captured.out
    assert TEST_TOKEN not in captured.err


@pytest.mark.parametrize(
    "menu_error",
    [
        TelegramForbiddenError("Forbidden", method="setChatMenuButton", status_code=403),
        TelegramBotError("Network error", method="setChatMenuButton", status_code=None),
    ],
    ids=["forbidden-403", "bot-error"],
)
def test_telegram_menu_button_failure_logs_and_continues(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    menu_error: Exception,
) -> None:
    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    monkeypatch.setattr(cli, "configure_logging", lambda _cfg: None)
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    recorded = _install_fake_runtime(monkeypatch, menu_error=menu_error)

    with caplog.at_level(logging.DEBUG, logger="refract"):
        code = _run_cli(["telegram"])

    assert code == 0
    assert recorded["events"] == ["menu", "app.create", "worker.start", "server.run", "worker.stop"]
    assert any(
        getattr(r, "event", None) == "telegram.cli.menu_button_failed" for r in caplog.records
    )
    assert TEST_TOKEN not in caplog.text


@pytest.mark.parametrize(
    "failure_mode",
    ["not_started", "oserror", "system_exit"],
    ids=["not-started", "oserror", "system-exit"],
)
def test_telegram_uvicorn_start_failure_stops_worker_and_exits_one(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    failure_mode: str,
) -> None:
    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    recorded = _install_fake_runtime(monkeypatch, server_run_behavior=failure_mode)

    code = _run_cli(["telegram"])

    captured = capsys.readouterr()
    assert code == 1
    assert str(port) in captured.err
    assert recorded["worker"].started is True
    assert recorded["worker"].stopped is True
    assert TEST_TOKEN not in captured.err


def test_telegram_keyboard_interrupt_stops_worker_and_exits_zero(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    recorded = _install_fake_runtime(monkeypatch, server_run_behavior="interrupt")

    code = _run_cli(["telegram"])

    assert code == 0
    assert recorded["worker"].started is True
    assert recorded["worker"].stopped is True


def test_telegram_command_rejects_host_option(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    _forbid_telegram_and_uvicorn(monkeypatch)

    code = _run_cli(["telegram", "--host", "0.0.0.0"])

    captured = capsys.readouterr()
    assert code == 2
    assert "unrecognized arguments: --host" in captured.err


def test_telegram_keeps_bound_socket_through_menu_call_passes_to_uvicorn_and_closes(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    port_held_during_menu = False

    def check_port_held() -> None:
        nonlocal port_held_during_menu
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
            if sys.platform != "win32":
                probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                probe.bind(("127.0.0.1", port))
            except OSError:
                port_held_during_menu = True

    recorded = _install_fake_runtime(monkeypatch, on_menu=check_port_held)

    code = _run_cli(["telegram"])

    assert code == 0
    assert port_held_during_menu is True
    assert len(recorded["server_sockets"]) == 1
    passed_sockets = recorded["server_sockets"][0]
    assert passed_sockets is not None
    assert len(passed_sockets) == 1
    assert recorded["server_socket_addresses"] == [[("127.0.0.1", port)]]
    assert passed_sockets[0].fileno() == -1


def test_telegram_windows_bind_does_not_set_so_reuseaddr(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)

    sockopts: list[tuple[int, int, Any]] = []
    real_socket_cls = socket.socket

    class RecordingSocket(real_socket_cls):
        def setsockopt(self, level: int, optname: int, value: Any, *args: Any) -> None:
            sockopts.append((level, optname, value))
            super().setsockopt(level, optname, value, *args)

    monkeypatch.setattr(cli.sys, "platform", "win32")
    monkeypatch.setattr(cli.socket, "socket", RecordingSocket)
    recorded = _install_fake_runtime(monkeypatch)

    code = _run_cli(["telegram"])

    assert code == 0
    assert len(recorded["server_sockets"]) == 1
    assert recorded["server_sockets"][0] is not None
    assert (socket.SOL_SOCKET, socket.SO_REUSEADDR, 1) not in sockopts


def test_telegram_prebound_socket_serves_real_uvicorn_and_releases_port(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import uvicorn

    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)

    class NoopBot:
        def __init__(self, _token: str) -> None:
            pass

        def set_chat_menu_button(self, _chat_id: int, _text: str, _url: str) -> dict[str, Any]:
            return {"ok": True, "result": True}

    class NoopWorker:
        def __init__(self, _config: TelegramConfig, _bot: Any) -> None:
            self.stopped = False

        def start(self) -> None:
            return None

        def stop(self) -> None:
            self.stopped = True

    servers: list[uvicorn.Server] = []
    passed_sockets: list[socket.socket] = []
    real_server_cls = uvicorn.Server

    class CapturingServer(real_server_cls):
        def __init__(self, config: uvicorn.Config) -> None:
            super().__init__(config)
            servers.append(self)

        def run(self, sockets: list[socket.socket] | None = None) -> None:
            if sockets:
                passed_sockets.extend(sockets)
            super().run(sockets=sockets)

    monkeypatch.setattr(telegram, "TelegramBotClient", NoopBot)
    monkeypatch.setattr(telegram, "AlertWorker", NoopWorker)
    monkeypatch.setattr(uvicorn, "Server", CapturingServer)

    result: list[int] = []
    thread = threading.Thread(target=lambda: result.append(cli._telegram()), daemon=True)
    thread.start()
    try:
        deadline = time.monotonic() + 5.0
        while not (servers and servers[0].started):
            assert time.monotonic() < deadline, "real uvicorn server did not start on bound socket"
            time.sleep(0.02)

        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with pytest.raises(urllib.error.HTTPError) as http_err:
            opener.open(f"http://127.0.0.1:{port}/miniapp/", timeout=2.0)
        assert http_err.value.code == 403
        http_err.value.close()
    finally:
        if servers:
            servers[0].should_exit = True
        thread.join(timeout=5.0)

    assert not thread.is_alive()
    assert result == [0]
    assert len(passed_sockets) == 1
    assert passed_sockets[0].fileno() == -1


def test_telegram_configured_non_loopback_host_binds_it_and_logs_warning(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    port = _free_loopback_port()
    _write_config(
        cli_home,
        BASE_CONFIG + TELEGRAM_SECTION.format(port=port) + 'host = "0.0.0.0"\n',
    )
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    monkeypatch.setattr(cli, "configure_logging", lambda _cfg: None)
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    recorded = _install_fake_runtime(monkeypatch)

    with caplog.at_level(logging.DEBUG, logger="refract"):
        code = _run_cli(["telegram"])

    assert code == 0
    _uv_app, uv_host, uv_port, _uv_kwargs = recorded["uvicorn_configs"][0]
    assert uv_host == "0.0.0.0"
    assert uv_port == port
    assert recorded["server_socket_addresses"] == [[("0.0.0.0", port)]]
    warnings = [
        record
        for record in caplog.records
        if getattr(record, "event", None) == "telegram.cli.non_loopback_host"
    ]
    assert warnings
    assert warnings[0].levelno == logging.WARNING
    assert getattr(warnings[0], "host", None) == "0.0.0.0"


def test_telegram_default_loopback_host_logs_no_non_loopback_warning(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    port = _free_loopback_port()
    _write_config(cli_home, BASE_CONFIG + TELEGRAM_SECTION.format(port=port))
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    monkeypatch.setattr(cli, "configure_logging", lambda _cfg: None)
    monkeypatch.setattr(logging.getLogger("refract"), "propagate", True)
    _install_fake_runtime(monkeypatch)

    with caplog.at_level(logging.DEBUG, logger="refract"):
        code = _run_cli(["telegram"])

    assert code == 0
    assert not any(
        getattr(record, "event", None) == "telegram.cli.non_loopback_host"
        for record in caplog.records
    )


@pytest.mark.skipif(not _ipv6_loopback_available(), reason="IPv6 loopback is not available")
def test_telegram_ipv6_loopback_host_binds_an_ipv6_socket(
    cli_home: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    port = _free_ipv6_loopback_port()
    _write_config(
        cli_home,
        BASE_CONFIG + TELEGRAM_SECTION.format(port=port) + 'host = "::1"\n',
    )
    monkeypatch.setenv("REFRACT_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
    recorded = _install_fake_runtime(monkeypatch)

    code = _run_cli(["telegram"])

    assert code == 0
    _uv_app, uv_host, uv_port, _uv_kwargs = recorded["uvicorn_configs"][0]
    assert (uv_host, uv_port) == ("::1", port)
    addresses = recorded["server_socket_addresses"]
    assert len(addresses) == 1
    assert addresses[0][0][:2] == ("::1", port)
