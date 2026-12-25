"""Tests for opt-in MCP bearer authentication."""

from __future__ import annotations

import hmac
import json
import os
import stat
from io import BytesIO
from pathlib import Path
from typing import Any
from urllib.error import HTTPError

import pytest
from starlette.testclient import TestClient

from refract import cli, daemon_control
from refract.api.mcp import app as server_app
from refract.config import ConfigurationLoadError, load_config

_V2026_VERSION = "2026-07-28"


def _config_text(*, daemon_extra: str = "") -> str:
    extra = f"{daemon_extra}\n" if daemon_extra else ""
    return (
        "schema_version = 4\n\n"
        "[daemon]\n"
        'default_profile = "balanced"\n'
        f"{extra}\n"
        "[[targets]]\n"
        'id = "primary"\n'
        'backend = "codex"\n\n'
        "[profiles.balanced]\n"
        'worker = "primary"\n'
        'review = "primary"\n'
        'advise = "primary"\n'
        'general = "primary"\n'
    )


def _write_config(home: Path, *, daemon_extra: str = "") -> Path:
    home.mkdir(parents=True, exist_ok=True)
    path = home / "config.toml"
    path.write_text(_config_text(daemon_extra=daemon_extra), encoding="utf-8")
    return path


@pytest.mark.python_only
def test_mcp_auth_config_defaults_to_false_and_loads_true(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    path = _write_config(home)
    default_cfg = load_config(path)
    assert getattr(default_cfg, "mcp_auth", None) is False

    _write_config(home, daemon_extra="mcp_auth = true")
    enabled_cfg = load_config(path)
    assert getattr(enabled_cfg, "mcp_auth", None) is True


@pytest.mark.parametrize("raw_value", ['"true"', "1", "0"], ids=["string", "int-one", "int-zero"])
@pytest.mark.python_only
def test_mcp_auth_rejects_non_boolean_values(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, raw_value: str
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    path = _write_config(home, daemon_extra=f"mcp_auth = {raw_value}")
    with pytest.raises(ConfigurationLoadError) as caught:
        load_config(path)
    assert len(caught.value.issues) == 1
    issue = caught.value.issues[0]
    assert issue.code == "bool_type"
    assert issue.loc == ("daemon", "mcp_auth")
    assert "true or false" in issue.msg


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_daemon_json_omits_mcp_token_and_creates_no_token_file_when_auth_off(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home))

    application = server_app.create_application(cfg, host="127.0.0.1", port=9331)
    async with application.router.lifespan_context(application):
        assert not (home / "mcp_token").exists()
        data = json.loads((home / "daemon.json").read_text(encoding="utf-8"))
        assert set(data) == {"token", "host", "port", "version", "pid", "ask_token"}
        assert "mcp_token" not in data


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_mcp_auth_creates_private_token_once_reuses_across_restarts_and_publishes_in_daemon_json(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = true"))

    token_path = home / "mcp_token"
    daemon_path = home / "daemon.json"

    app1 = server_app.create_application(cfg, host="127.0.0.1", port=9332)
    async with app1.router.lifespan_context(app1):
        assert token_path.is_file()
        assert os.name == "nt" or stat.S_IMODE(token_path.stat().st_mode) == 0o600
        mcp_token = token_path.read_text(encoding="utf-8").strip()
        assert len(mcp_token) == 64
        assert int(mcp_token, 16) >= 0

        data1 = json.loads(daemon_path.read_text(encoding="utf-8"))
        assert set(data1) == {"token", "host", "port", "version", "pid", "ask_token", "mcp_token"}
        assert data1["mcp_token"] == mcp_token
        assert data1["token"] != mcp_token
        assert app1.state.refract_dashboard.shutdown_token == data1["token"]
        first_shutdown_token = data1["token"]

    assert not daemon_path.exists()
    assert token_path.read_text(encoding="utf-8").strip() == mcp_token

    app2 = server_app.create_application(cfg, host="127.0.0.1", port=9332)
    async with app2.router.lifespan_context(app2):
        data2 = json.loads(daemon_path.read_text(encoding="utf-8"))
        assert set(data2) == {"token", "host", "port", "version", "pid", "ask_token", "mcp_token"}
        assert data2["mcp_token"] == mcp_token
        assert data2["token"] != first_shutdown_token
        assert data2["token"] != mcp_token
        assert app2.state.refract_dashboard.shutdown_token == data2["token"]

    assert not daemon_path.exists()
    assert mcp_token not in caplog.text


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_mcp_auth_reuses_preexisting_token_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = true"))
    token_path = home / "mcp_token"
    token_path.write_text("custom-preexisting-token\n", encoding="utf-8")
    if os.name != "nt":
        token_path.chmod(0o644)

    application = server_app.create_application(cfg, host="127.0.0.1", port=9333)
    async with application.router.lifespan_context(application):
        data = json.loads((home / "daemon.json").read_text(encoding="utf-8"))
        assert data["mcp_token"] == "custom-preexisting-token"
    assert token_path.read_text(encoding="utf-8") == "custom-preexisting-token\n"
    assert os.name == "nt" or stat.S_IMODE(token_path.stat().st_mode) == 0o600


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_mcp_auth_regenerates_empty_token_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = true"))
    token_path = home / "mcp_token"
    token_path.write_text("   \n", encoding="utf-8")

    application = server_app.create_application(cfg, host="127.0.0.1", port=9334)
    async with application.router.lifespan_context(application):
        assert os.name == "nt" or stat.S_IMODE(token_path.stat().st_mode) == 0o600
        mcp_token = token_path.read_text(encoding="utf-8").strip()
        assert len(mcp_token) == 64
        data = json.loads((home / "daemon.json").read_text(encoding="utf-8"))
        assert data["mcp_token"] == mcp_token


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_mcp_auth_leaves_existing_token_file_alone_when_auth_off(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = false"))
    token_path = home / "mcp_token"
    token_path.write_text("keep-me\n", encoding="utf-8")

    application = server_app.create_application(cfg, host="127.0.0.1", port=9335)
    async with application.router.lifespan_context(application):
        data = json.loads((home / "daemon.json").read_text(encoding="utf-8"))
        assert "mcp_token" not in data
    assert token_path.read_text(encoding="utf-8") == "keep-me\n"


def _mcp_post(
    client: TestClient,
    method: str = "tools/list",
    *,
    auth_header: str | None = None,
    extra_headers: dict[str, str] | None = None,
) -> Any:
    headers = {
        "Content-Type": "application/json",
        "Accept": "application/json, text/event-stream",
        "MCP-Protocol-Version": _V2026_VERSION,
        "Mcp-Method": method,
    }
    if auth_header is not None:
        headers["Authorization"] = auth_header
    if extra_headers:
        headers.update(extra_headers)
    body = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": _V2026_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {"name": "refract-test", "version": "0"},
            },
        },
    }
    return client.post("/mcp", json=body, headers=headers)


def _mcp_messages(response: Any) -> list[dict[str, Any]]:
    if response.headers.get("content-type", "").startswith("text/event-stream"):
        return [
            json.loads(line.removeprefix("data:").strip())
            for line in response.text.splitlines()
            if line.startswith("data:") and line.removeprefix("data:").strip()
        ]
    return [response.json()]


@pytest.mark.parametrize(
    "header_builder",
    [
        lambda _token: None,
        lambda _token: "",
        lambda _token: "Bearer",
        lambda _token: "Bearer ",
        lambda _token: "Bearer wrong-token",
        lambda token: f"Basic {token}",
        lambda token: f"Bearer  {token}",
        lambda token: f"Bearer {token} ",
        lambda token: f"Bearer {token[:-1]}",
    ],
    ids=[
        "missing",
        "empty",
        "scheme-only",
        "empty-bearer",
        "wrong-token",
        "wrong-scheme",
        "extra-leading-space",
        "trailing-space",
        "truncated-token",
    ],
)
@pytest.mark.python_only
def test_mcp_auth_on_rejects_missing_and_invalid_headers_with_401(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, header_builder: Any
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = true"))
    application = server_app.create_application(cfg, host="127.0.0.1", port=9336)

    with TestClient(application, base_url="http://127.0.0.1:9336") as client:
        token = (home / "mcp_token").read_text(encoding="utf-8").strip()
        response = _mcp_post(client, auth_header=header_builder(token))
        assert response.status_code == 401
        assert response.headers.get("www-authenticate") == "Bearer"
        assert response.json() == {"error": "Unauthorized"}

        get_response = client.get("/mcp")
        assert get_response.status_code == 401


@pytest.mark.asyncio
@pytest.mark.python_only
async def test_mcp_auth_on_rejects_duplicate_authorization_headers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = true"))
    application = server_app.create_application(cfg, host="127.0.0.1", port=9337)

    async with application.router.lifespan_context(application):
        token = (home / "mcp_token").read_text(encoding="utf-8").strip()
        sent: list[dict[str, Any]] = []

        async def receive() -> dict[str, Any]:
            return {"type": "http.request", "body": b"{}", "more_body": False}

        async def send(message: dict[str, Any]) -> None:
            sent.append(message)

        scope = {
            "type": "http",
            "asgi": {"version": "3.0"},
            "http_version": "1.1",
            "method": "POST",
            "scheme": "http",
            "path": "/mcp",
            "raw_path": b"/mcp",
            "query_string": b"",
            "headers": [
                (b"host", b"127.0.0.1:9337"),
                (b"authorization", f"Bearer {token}".encode()),
                (b"authorization", f"Bearer {token}".encode()),
            ],
            "client": ("127.0.0.1", 12345),
            "server": ("127.0.0.1", 9337),
        }
        await application(scope, receive, send)
        start = next(msg for msg in sent if msg["type"] == "http.response.start")
        assert start["status"] == 401


@pytest.mark.python_only
def test_mcp_auth_on_accepts_valid_bearer_and_uses_hmac_compare_digest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = true"))

    calls: list[tuple[Any, Any]] = []
    real_compare = hmac.compare_digest

    def tracking_compare(left: Any, right: Any) -> bool:
        calls.append((left, right))
        return real_compare(left, right)

    monkeypatch.setattr(hmac, "compare_digest", tracking_compare)

    app1 = server_app.create_application(cfg, host="127.0.0.1", port=9338)
    with TestClient(app1, base_url="http://127.0.0.1:9338") as client:
        token = (home / "mcp_token").read_text(encoding="utf-8").strip()

        denied = _mcp_post(client, auth_header="Bearer wrong")
        assert denied.status_code == 401
        assert len(calls) == 1

        allowed = _mcp_post(client, auth_header=f"Bearer {token}")
        assert allowed.status_code == 200, allowed.text
        assert len(_mcp_messages(allowed)[-1]["result"]["tools"]) == 12
        assert len(calls) == 2

        lowercase_scheme = _mcp_post(client, auth_header=f"bearer {token}")
        assert lowercase_scheme.status_code == 200, lowercase_scheme.text

        # Transport security still blocks non-loopback Host even with a valid bearer token.
        rebinding = _mcp_post(
            client,
            auth_header=f"Bearer {token}",
            extra_headers={"Host": "evil.example:9338"},
        )
        assert rebinding.status_code == 421

    # Restart keeps the same MCP token and accepts it immediately.
    app2 = server_app.create_application(cfg, host="127.0.0.1", port=9338)
    with TestClient(app2, base_url="http://127.0.0.1:9338") as client2:
        restarted = _mcp_post(client2, auth_header=f"Bearer {token}")
        assert restarted.status_code == 200, restarted.text
        assert len(_mcp_messages(restarted)[-1]["result"]["tools"]) == 12


@pytest.mark.python_only
def test_mcp_auth_on_leaves_ask_and_dashboard_unaffected(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = true"))
    application = server_app.create_application(cfg, host="127.0.0.1", port=9339)

    with TestClient(application, base_url="http://127.0.0.1:9339", client=("127.0.0.1", 1234)) as client:
        daemon_data = json.loads((home / "daemon.json").read_text(encoding="utf-8"))
        mcp_token = daemon_data["mcp_token"]
        shutdown_token = daemon_data["token"]

        assert client.get("/dashboard/api/jobs").status_code == 200
        assert client.get("/dashboard/api/targets").status_code == 200
        assert client.get("/dashboard/api/stats").status_code == 200

        # /ask is not wrapped by MCP auth: a malformed body hits /ask validation (400), not MCP 401.
        ask_resp = client.post("/ask", json={"token": "", "question": ""})
        assert ask_resp.status_code == 400

        # Shutdown still uses daemon.json token, never mcp_token.
        exits: list[bool] = []
        application.state.refract_dashboard.request_exit = lambda: exits.append(True)
        wrong_shutdown = client.post(
            "/dashboard/api/shutdown",
            headers={"Authorization": f"Bearer {mcp_token}"},
        )
        assert wrong_shutdown.status_code == 401
        assert not exits

        right_shutdown = client.post(
            "/dashboard/api/shutdown",
            headers={"Authorization": f"Bearer {shutdown_token}"},
        )
        assert right_shutdown.status_code == 200
        assert exits == [True]


@pytest.mark.python_only
def test_status_and_daemon_answers_report_running_when_mcp_auth_returns_401(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="port = 9340\nmcp_auth = true"))
    application = server_app.create_application(cfg, host="127.0.0.1", port=9340)

    with TestClient(application, base_url="http://127.0.0.1:9340") as client:
        def forward_probe(request: Any, timeout: float = 2) -> Any:
            url = request if isinstance(request, str) else request.full_url
            path = "/" + url.split("/", 3)[3]
            response = client.get(path)
            if response.status_code >= 400:
                raise HTTPError(url, response.status_code, "Unauthorized", response.headers, BytesIO(response.content))  # type: ignore[arg-type]
            return BytesIO(response.content)

        monkeypatch.setattr(cli, "urlopen", forward_probe)
        monkeypatch.setattr(daemon_control, "open_direct", forward_probe)

        payload, code = cli.status_report(cfg)
        assert code == 0
        assert payload["running"] is True
        assert payload["pid"] == os.getpid()
        assert daemon_control.daemon_answers("127.0.0.1", 9340) is True


@pytest.mark.parametrize(
    "auth_header",
    [None, "Bearer ", "Bearer wrong-token", "Basic dXNlcjpwYXNz"],
    ids=["missing", "empty-bearer", "wrong-bearer", "basic"],
)
@pytest.mark.python_only
def test_mcp_auth_off_ignores_authorization_header(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, auth_header: str | None
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = false"))
    application = server_app.create_application(cfg, host="127.0.0.1", port=9341)

    with TestClient(application, base_url="http://127.0.0.1:9341") as client:
        response = _mcp_post(client, auth_header=auth_header)
        assert response.status_code == 200, response.text
        assert len(_mcp_messages(response)[-1]["result"]["tools"]) == 12


@pytest.mark.python_only
def test_mcp_auth_on_2025_session_round_trip(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra="mcp_auth = true"))
    application = server_app.create_application(cfg, host="127.0.0.1", port=9342)

    with TestClient(application, base_url="http://127.0.0.1:9342") as client:
        token = (home / "mcp_token").read_text(encoding="utf-8").strip()
        base_headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        auth_headers = {**base_headers, "Authorization": f"Bearer {token}"}
        initialize = {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "legacy", "version": "0"},
            },
        }
        assert client.post("/mcp", json=initialize, headers=base_headers).status_code == 401
        response = client.post("/mcp", json=initialize, headers=auth_headers)
        assert response.status_code == 200, response.text
        session_id = response.headers["Mcp-Session-Id"]

        session_headers = {
            **auth_headers,
            "Mcp-Session-Id": session_id,
            "MCP-Protocol-Version": "2025-06-18",
        }
        ack = client.post("/mcp", json={"jsonrpc": "2.0", "method": "notifications/initialized"}, headers=session_headers)
        assert ack.status_code == 202, ack.text

        listed = client.post("/mcp", json={"jsonrpc": "2.0", "id": 2, "method": "tools/list"}, headers=session_headers)
        assert listed.status_code == 200, listed.text
        assert len(_mcp_messages(listed)[-1]["result"]["tools"]) == 12

        # Dropping Authorization on an active session still returns 401.
        unauth_headers = {k: v for k, v in session_headers.items() if k != "Authorization"}
        assert client.post("/mcp", json={"jsonrpc": "2.0", "id": 3, "method": "tools/list"}, headers=unauth_headers).status_code == 401


@pytest.mark.python_only
def test_mcp_auth_on_when_config_loaded_in_lifespan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    _write_config(home, daemon_extra="port = 9343\nmcp_auth = true")
    application = server_app.create_application(None, host="127.0.0.1", port=9343)

    with TestClient(application, base_url="http://127.0.0.1:9343") as client:
        token = (home / "mcp_token").read_text(encoding="utf-8").strip()
        assert _mcp_post(client, auth_header=None).status_code == 401
        assert _mcp_post(client, auth_header=f"Bearer {token}").status_code == 200


# Remote access mode: the bearer rule for /mcp and the login token.

_REMOTE_PEER = ("203.0.113.5", 4000)
_LOOPBACK_PEER = ("127.0.0.1", 4000)


def _remote_application(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, daemon_extra: str = "remote_access = true", host: str = "0.0.0.0"
) -> tuple[Any, Path]:
    home = tmp_path / "home"
    monkeypatch.setenv("REFRACT_HOME", str(home))
    monkeypatch.setattr(server_app, "configure_logging", lambda _settings: None)
    cfg = load_config(_write_config(home, daemon_extra=daemon_extra))
    return server_app.create_application(cfg, host=host, port=9350), home


def _token(home: Path) -> str:
    return (home / "mcp_token").read_text(encoding="utf-8").strip()


@pytest.mark.parametrize(
    "auth_header",
    [None, "Bearer wrong-token", "Basic dXNlcjpwYXNz"],
    ids=["missing", "wrong", "basic"],
)
@pytest.mark.python_only
def test_remote_mode_requires_the_bearer_token_for_a_client_that_is_not_loopback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, auth_header: str | None
) -> None:
    application, home = _remote_application(tmp_path, monkeypatch)
    with TestClient(application, base_url="http://203.0.113.9:9350", client=_REMOTE_PEER) as client:
        denied = _mcp_post(client, auth_header=auth_header)
        assert denied.status_code == 401
        assert denied.headers.get("www-authenticate") == "Bearer"
        allowed = _mcp_post(client, auth_header=f"Bearer {_token(home)}")
        assert allowed.status_code == 200, allowed.text
        assert len(_mcp_messages(allowed)[-1]["result"]["tools"]) == 12


@pytest.mark.python_only
def test_remote_mode_requires_the_bearer_token_for_a_loopback_client_with_a_foreign_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    application, home = _remote_application(tmp_path, monkeypatch)
    with TestClient(application, base_url="http://127.0.0.1:9350", client=_LOOPBACK_PEER) as client:
        foreign = {"Host": "rebind.example:9350"}
        assert _mcp_post(client, extra_headers=foreign).status_code == 401
        assert _mcp_post(client, auth_header="Bearer wrong", extra_headers=foreign).status_code == 401
        allowed = _mcp_post(client, auth_header=f"Bearer {_token(home)}", extra_headers=foreign)
        assert allowed.status_code == 200, allowed.text


@pytest.mark.python_only
def test_remote_mode_keeps_the_mcp_auth_rule_for_a_loopback_client_with_a_loopback_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    application, _ = _remote_application(tmp_path, monkeypatch)
    with TestClient(application, base_url="http://127.0.0.1:9350", client=_LOOPBACK_PEER) as client:
        assert _mcp_post(client).status_code == 200


@pytest.mark.python_only
def test_remote_mode_with_mcp_auth_on_still_requires_the_bearer_for_a_loopback_client(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    application, home = _remote_application(
        tmp_path, monkeypatch, daemon_extra="remote_access = true\nmcp_auth = true"
    )
    with TestClient(application, base_url="http://127.0.0.1:9350", client=_LOOPBACK_PEER) as client:
        assert _mcp_post(client).status_code == 401
        assert _mcp_post(client, auth_header=f"Bearer {_token(home)}").status_code == 200


@pytest.mark.python_only
def test_remote_access_off_keeps_the_mcp_rule_for_a_loopback_client_with_a_foreign_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    application, _ = _remote_application(tmp_path, monkeypatch, daemon_extra="", host="127.0.0.1")
    with TestClient(application, base_url="http://127.0.0.1:9350", client=_LOOPBACK_PEER) as client:
        # The MCP SDK Host check answers, not the bearer rule.
        assert _mcp_post(client, extra_headers={"Host": "rebind.example:9350"}).status_code == 421
        assert _mcp_post(client).status_code == 200


@pytest.mark.python_only
def test_remote_mode_creates_the_token_file_and_keeps_it_out_of_daemon_json_when_mcp_auth_is_off(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    application, home = _remote_application(tmp_path, monkeypatch)
    with TestClient(application, base_url="http://127.0.0.1:9350", client=_LOOPBACK_PEER):
        token = _token(home)
        assert len(token) == 64
        assert os.name == "nt" or stat.S_IMODE((home / "mcp_token").stat().st_mode) == 0o600
        data = json.loads((home / "daemon.json").read_text(encoding="utf-8"))
        assert "mcp_token" not in data
        assert data["host"] == "127.0.0.1"
        state = application.state.refract_dashboard
        assert state.remote_access is True
        assert state.login_token == token
    assert application.state.refract_dashboard.remote_access is False
    assert application.state.refract_dashboard.login_token == ""


@pytest.mark.python_only
def test_remote_access_off_leaves_the_dashboard_state_closed_and_creates_no_token_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    application, home = _remote_application(tmp_path, monkeypatch, daemon_extra="", host="127.0.0.1")
    with TestClient(application, base_url="http://127.0.0.1:9350", client=_LOOPBACK_PEER):
        state = application.state.refract_dashboard
        assert state.remote_access is False
        assert state.login_token == ""
        assert not (home / "mcp_token").exists()


@pytest.mark.python_only
def test_the_mcp_token_logs_a_client_in_and_opens_the_dashboard_api(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    application, home = _remote_application(tmp_path, monkeypatch)
    base = "http://203.0.113.9:9350"
    headers = {"Origin": base, "X-Refract-Dashboard": "1", "Content-Type": "application/json"}
    with TestClient(application, base_url=base, client=_REMOTE_PEER) as client:
        token = _token(home)
        assert client.get("/dashboard/api/targets").status_code == 401
        assert client.post("/dashboard/api/login", json={"token": "wrong"}, headers=headers).status_code == 401
        login = client.post("/dashboard/api/login", json={"token": token}, headers=headers)
        assert login.status_code == 204
        client.cookies.clear()
        session_id = login.cookies.get("refract_session") or login.headers["set-cookie"].split(";")[0].split("=", 1)[1]
        assert client.get("/dashboard/api/targets", headers={"Cookie": f"refract_session={session_id}"}).status_code == 200
        shutdown = client.post(
            "/dashboard/api/shutdown",
            json={},
            headers={**headers, "Cookie": f"refract_session={session_id}", "Authorization": f"Bearer {token}"},
        )
        assert shutdown.status_code == 403
    assert token not in caplog.text
    assert session_id not in caplog.text


# ---- black-box tests: the daemon of tests/contract/conftest.py runs as a subprocess (Python or REFRACT_BIN) ----------

def _bb_daemon(tmp_path: Path, daemon_toml: str = ""):
    from tests.contract.conftest import ContractDaemon

    instance = ContractDaemon(tmp_path)
    if daemon_toml:
        path = instance.config_path
        path.write_text(path.read_text(encoding="utf-8").replace("[daemon]\n", f"[daemon]\n{daemon_toml}", 1), encoding="utf-8")
    return instance


def _bb_initialize(daemon, headers=None):
    body = {
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "bb", "version": "1"}},
    }
    base = {
        "Host": f"127.0.0.1:{daemon.port}", "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
    }
    return daemon.http_request("POST", "/mcp", body=body, headers={**base, **(headers or {})})


def _bb_job_count(daemon) -> int:
    return daemon.query_db("SELECT COUNT(*) AS n FROM jobs")[0]["n"]


def test_blackbox_auth_off_publishes_no_mcp_token_and_creates_no_token_file(tmp_path):
    instance = _bb_daemon(tmp_path)
    try:
        instance.start()
        info = json.loads((instance.home / "daemon.json").read_text(encoding="utf-8"))
        assert {"token", "host", "port", "version", "pid"} <= set(info)
        assert "mcp_token" not in info
        assert not (instance.home / "mcp_token").exists()
        assert _bb_initialize(instance, {"Authorization": "Bearer ignored"}).status == 200
    finally:
        instance.stop()


def test_blackbox_auth_on_checks_the_bearer_before_any_tool_runs(tmp_path):
    instance = _bb_daemon(tmp_path, "mcp_auth = true\n")
    try:
        instance.start()
        info = json.loads((instance.home / "daemon.json").read_text(encoding="utf-8"))
        token = info["mcp_token"]
        assert token == (instance.home / "mcp_token").read_text(encoding="utf-8").strip()
        if os.name != "nt":
            assert stat.S_IMODE((instance.home / "mcp_token").stat().st_mode) == 0o600
            assert stat.S_IMODE((instance.home / "daemon.json").stat().st_mode) == 0o600
        submit = {
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "submit", "arguments": {"path": str(instance.repo), "agent": "advise", "prompt": "x"}},
        }
        base = {"Accept": "application/json, text/event-stream", "Content-Type": "application/json"}
        for headers in (
            {},
            {"Authorization": "Bearer wrong"},
            {"Authorization": "Basic " + token},
            {"Authorization": token},
            {"Authorization": "Bearer"},
        ):
            denied = instance.http_request("POST", "/mcp", body=submit, headers={**base, **headers})
            assert denied.status == 401, headers
            assert denied.json() == {"error": "Unauthorized"}
            assert denied.headers["www-authenticate"] == "Bearer"
            assert denied.headers["cache-control"] == "no-store"
        assert instance.http_request("GET", "/mcp", headers=base).status == 401
        assert instance.http_request("DELETE", "/mcp", headers=base).status == 401
        assert _bb_job_count(instance) == 0
        assert _bb_initialize(instance, {"Authorization": f"bearer {token}"}).status == 200
        assert _bb_initialize(instance, {"Authorization": f"BEARER {token}"}).status == 200
    finally:
        instance.stop()


def test_blackbox_auth_on_rejects_a_duplicate_authorization_header(tmp_path):
    import http.client

    instance = _bb_daemon(tmp_path, "mcp_auth = true\n")
    try:
        instance.start()
        token = json.loads((instance.home / "daemon.json").read_text(encoding="utf-8"))["mcp_token"]
        connection = http.client.HTTPConnection("127.0.0.1", instance.port, timeout=10)
        try:
            connection.putrequest("POST", "/mcp")
            connection.putheader("Content-Type", "application/json")
            connection.putheader("Accept", "application/json, text/event-stream")
            connection.putheader("Authorization", f"Bearer {token}")
            connection.putheader("Authorization", f"Bearer {token}")
            body = b"{}"
            connection.putheader("Content-Length", str(len(body)))
            connection.endheaders(body)
            assert connection.getresponse().status == 401
        finally:
            connection.close()
    finally:
        instance.stop()


def test_blackbox_the_token_file_survives_a_restart_and_an_empty_file_is_regenerated(tmp_path):
    instance = _bb_daemon(tmp_path, "mcp_auth = true\n")
    try:
        instance.start()
        first = json.loads((instance.home / "daemon.json").read_text(encoding="utf-8"))["mcp_token"]
        assert len(first) == 64
        instance.restart()
        assert json.loads((instance.home / "daemon.json").read_text(encoding="utf-8"))["mcp_token"] == first
        instance.stop()
        (instance.home / "mcp_token").write_text("", encoding="utf-8")
        instance.start()
        second = json.loads((instance.home / "daemon.json").read_text(encoding="utf-8"))["mcp_token"]
        assert second and second != first
        assert (instance.home / "mcp_token").read_text(encoding="utf-8").strip() == second
    finally:
        instance.stop()


def test_blackbox_remote_mode_needs_the_bearer_for_a_foreign_host_only(tmp_path):
    instance = _bb_daemon(tmp_path, "remote_access = true\n")
    try:
        instance.start()
        info = json.loads((instance.home / "daemon.json").read_text(encoding="utf-8"))
        assert "mcp_token" not in info  # mcp_auth is off: the file holds the token, daemon.json does not
        token = (instance.home / "mcp_token").read_text(encoding="utf-8").strip()
        assert len(token) == 64
        assert _bb_initialize(instance).status == 200
        foreign = {"Host": f"daemon.example:{instance.port}"}
        assert _bb_initialize(instance, foreign).status == 401
        accepted = _bb_initialize(instance, {**foreign, "Authorization": f"Bearer {token}"})
        assert accepted.status != 401
    finally:
        instance.stop()
