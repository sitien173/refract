"""Black-box tests for opt-in MCP bearer authentication and the MCP token in remote access mode."""

from __future__ import annotations

import http.client
import json
import os
import re
import stat
import subprocess
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import pytest

from tests.contract.conftest import ContractDaemon
from tests.harness import refract_command

_V2026_VERSION = "2026-07-28"
_ACCEPT = {"Accept": "application/json, text/event-stream", "Content-Type": "application/json"}


@contextmanager
def _daemon(tmp_path: Path, daemon_toml: str = "", *, token_file: str | None = None) -> Iterator[ContractDaemon]:
    """A started daemon with extra [daemon] keys, DEBUG logging, and optionally a token file written before the start."""
    instance = ContractDaemon(tmp_path)
    path = instance.config_path
    text = path.read_text(encoding="utf-8").replace('level = "WARNING"', 'level = "DEBUG"', 1)
    path.write_text(text.replace("[daemon]\n", f"[daemon]\n{daemon_toml}", 1), encoding="utf-8")
    if token_file is not None:
        (instance.home / "mcp_token").write_text(token_file, encoding="utf-8")
        if os.name != "nt":
            (instance.home / "mcp_token").chmod(0o644)
    try:
        instance.start()
        yield instance
    finally:
        instance.stop()


def _daemon_json(instance: ContractDaemon) -> dict[str, Any]:
    return json.loads((instance.home / "daemon.json").read_text(encoding="utf-8"))


def _token(instance: ContractDaemon) -> str:
    return (instance.home / "mcp_token").read_text(encoding="utf-8").strip()


def _assert_private(path: Path) -> None:
    assert os.name == "nt" or stat.S_IMODE(path.stat().st_mode) == 0o600


def _logs(instance: ContractDaemon) -> str:
    files = [instance.log_file, *instance.home.rglob("*.log")]
    return "".join(path.read_text(encoding="utf-8", errors="replace") for path in files)


def _initialize(instance: ContractDaemon, headers: dict[str, str] | None = None):
    body = {
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "bb", "version": "1"}},
    }
    base = {"Host": f"127.0.0.1:{instance.port}", **_ACCEPT}
    return instance.http_request("POST", "/mcp", body=body, headers={**base, **(headers or {})})


def _tools_list(instance: ContractDaemon, headers: dict[str, str] | None = None):
    meta = {
        "io.modelcontextprotocol/protocolVersion": _V2026_VERSION,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "refract-test", "version": "0"},
    }
    base = {**_ACCEPT, "MCP-Protocol-Version": _V2026_VERSION, "Mcp-Method": "tools/list"}
    body = {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": meta}}
    return instance.http_request("POST", "/mcp", body=body, headers={**base, **(headers or {})})


def _messages(response: Any) -> list[dict[str, Any]]:
    if response.headers.get("content-type", "").startswith("text/event-stream"):
        lines = response.body.decode("utf-8").splitlines()
        return [json.loads(line[5:]) for line in lines if line.startswith("data:") and line[5:].strip()]
    return [response.json()]


def _tool_count(response: Any) -> int:
    assert response.status == 200, response.body
    return len(_messages(response)[-1]["result"]["tools"])


def _shutdown(instance: ContractDaemon, token: str):
    return instance.http_request("POST", "/dashboard/api/shutdown", headers={"Authorization": f"Bearer {token}"})


def _shutdown_and_wait(instance: ContractDaemon) -> None:
    """Stop the daemon through its own route, so it removes daemon.json itself."""
    process = instance.process
    assert process is not None
    assert _shutdown(instance, _daemon_json(instance)["token"]).status == 200
    process.wait(timeout=30)


def test_blackbox_auth_off_publishes_no_mcp_token_and_creates_no_token_file(tmp_path):
    with _daemon(tmp_path) as instance:
        info = _daemon_json(instance)
        assert set(info) == {"token", "host", "port", "version", "pid", "ask_token"}
        assert not (instance.home / "mcp_token").exists()
        assert _initialize(instance, {"Authorization": "Bearer ignored"}).status == 200


@pytest.mark.parametrize(
    "auth_header",
    [None, "Bearer ", "Bearer wrong-token", "Basic dXNlcjpwYXNz"],
    ids=["missing", "empty-bearer", "wrong-bearer", "basic"],
)
def test_blackbox_auth_off_ignores_the_authorization_header(tmp_path, auth_header):
    with _daemon(tmp_path) as instance:
        headers = {} if auth_header is None else {"Authorization": auth_header}
        assert _tool_count(_tools_list(instance, headers)) == 10


def test_blackbox_auth_off_leaves_an_existing_token_file_alone(tmp_path):
    with _daemon(tmp_path, "mcp_auth = false\n", token_file="keep-me\n") as instance:
        assert "mcp_token" not in _daemon_json(instance)
        assert (instance.home / "mcp_token").read_text(encoding="utf-8") == "keep-me\n"


def test_blackbox_auth_on_reuses_an_existing_token_file_and_makes_it_private(tmp_path):
    with _daemon(tmp_path, "mcp_auth = true\n", token_file="custom-preexisting-token\n") as instance:
        assert _daemon_json(instance)["mcp_token"] == "custom-preexisting-token"
        assert (instance.home / "mcp_token").read_text(encoding="utf-8") == "custom-preexisting-token\n"
        _assert_private(instance.home / "mcp_token")
        assert _initialize(instance, {"Authorization": "Bearer custom-preexisting-token"}).status == 200


def test_blackbox_auth_on_checks_the_bearer_before_any_tool_runs(tmp_path):
    with _daemon(tmp_path, "mcp_auth = true\n") as instance:
        token = _daemon_json(instance)["mcp_token"]
        assert token == _token(instance)
        _assert_private(instance.home / "mcp_token")
        _assert_private(instance.home / "daemon.json")
        submit = {
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "submit", "arguments": {"path": str(instance.repo), "agent": "advise", "prompt": "x"}},
        }
        for headers in (
            {},
            {"Authorization": ""},
            {"Authorization": "Bearer wrong"},
            {"Authorization": "Basic " + token},
            {"Authorization": token},
            {"Authorization": "Bearer"},
            {"Authorization": "Bearer "},
            {"Authorization": f"Bearer  {token}"},
            {"Authorization": f"Bearer {token[:-1]}"},
        ):
            denied = instance.http_request("POST", "/mcp", body=submit, headers={**_ACCEPT, **headers})
            assert denied.status == 401, headers
            assert denied.json() == {"error": "Unauthorized"}
            assert denied.headers["www-authenticate"] == "Bearer"
            assert denied.headers["cache-control"] == "no-store"
        assert instance.http_request("GET", "/mcp", headers=_ACCEPT).status == 401
        assert instance.http_request("DELETE", "/mcp", headers=_ACCEPT).status == 401
        assert instance.query_db("SELECT COUNT(*) AS n FROM jobs")[0]["n"] == 0
        assert _initialize(instance, {"Authorization": f"bearer {token}"}).status == 200
        assert _initialize(instance, {"Authorization": f"BEARER {token}"}).status == 200
        assert _tool_count(_tools_list(instance, {"Authorization": f"Bearer {token}"})) == 10
        # The Host check still refuses a foreign Host that carries a valid token.
        rebinding = {"Authorization": f"Bearer {token}", "Host": f"evil.example:{instance.port}"}
        assert _tools_list(instance, rebinding).status == 421


def test_blackbox_auth_on_rejects_a_duplicate_authorization_header(tmp_path):
    with _daemon(tmp_path, "mcp_auth = true\n") as instance:
        token = _daemon_json(instance)["mcp_token"]
        connection = http.client.HTTPConnection("127.0.0.1", instance.port, timeout=10)
        try:
            connection.putrequest("POST", "/mcp")
            connection.putheader("Content-Type", "application/json")
            connection.putheader("Accept", "application/json, text/event-stream")
            connection.putheader("Authorization", f"Bearer {token}")
            connection.putheader("Authorization", f"Bearer {token}")
            connection.putheader("Content-Length", "2")
            connection.endheaders(b"{}")
            assert connection.getresponse().status == 401
        finally:
            connection.close()


def test_blackbox_the_token_file_survives_a_restart_and_an_empty_file_is_regenerated(tmp_path):
    keys = {"token", "host", "port", "version", "pid", "ask_token", "mcp_token"}
    with _daemon(tmp_path, "mcp_auth = true\n") as instance:
        first = _daemon_json(instance)
        assert set(first) == keys
        mcp_token = first["mcp_token"]
        assert re.fullmatch(r"[0-9a-f]{64}", mcp_token)
        assert first["token"] != mcp_token
        _shutdown_and_wait(instance)
        assert not (instance.home / "daemon.json").exists()
        assert _token(instance) == mcp_token

        instance.restart()
        second = _daemon_json(instance)
        assert set(second) == keys
        assert second["mcp_token"] == mcp_token
        assert second["token"] not in (first["token"], mcp_token)
        assert _tool_count(_tools_list(instance, {"Authorization": f"Bearer {mcp_token}"})) == 10
        assert mcp_token not in _logs(instance)

        instance.stop()
        (instance.home / "mcp_token").write_text("   \n", encoding="utf-8")
        instance.start()
        regenerated = _daemon_json(instance)["mcp_token"]
        assert re.fullmatch(r"[0-9a-f]{64}", regenerated) and regenerated != mcp_token
        assert _token(instance) == regenerated
        _assert_private(instance.home / "mcp_token")


def test_blackbox_auth_on_leaves_ask_the_dashboard_and_shutdown_on_their_own_rules(tmp_path):
    with _daemon(tmp_path, "mcp_auth = true\n") as instance:
        info = _daemon_json(instance)
        for path in ("/dashboard/api/jobs", "/dashboard/api/targets", "/dashboard/api/stats"):
            assert instance.http_request("GET", path).status == 200, path
        # /ask answers with its own validation error, not with the MCP 401.
        assert instance.http_request("POST", "/ask", body={"token": "", "question": ""}).status == 400
        assert _shutdown(instance, info["mcp_token"]).status == 401
        assert instance.http_request("GET", "/dashboard/api/jobs").status == 200
        _shutdown_and_wait(instance)


def test_blackbox_status_reports_a_running_daemon_that_requires_the_bearer(tmp_path):
    with _daemon(tmp_path, "mcp_auth = true\n") as instance:
        assert instance.http_request("GET", "/mcp").status == 401
        done = subprocess.run(
            [*refract_command(), "status"], env=instance.env(), capture_output=True, text=True, timeout=30, check=False,
        )
        assert done.returncode == 0, done.stderr
        payload = json.loads(done.stdout)
        assert payload["running"] is True
        assert payload["pid"] == _daemon_json(instance)["pid"]


def test_blackbox_auth_on_2025_session_round_trip(tmp_path):
    with _daemon(tmp_path, "mcp_auth = true\n") as instance:
        auth = {**_ACCEPT, "Authorization": f"Bearer {_token(instance)}"}
        initialize = {
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "old", "version": "0"}},
        }

        def post(body, headers):
            return instance.http_request("POST", "/mcp", body=body, headers=headers)

        assert post(initialize, _ACCEPT).status == 401
        response = post(initialize, auth)
        assert response.status == 200, response.body
        session = {**auth, "Mcp-Session-Id": response.headers["mcp-session-id"], "MCP-Protocol-Version": "2025-06-18"}
        ack = post({"jsonrpc": "2.0", "method": "notifications/initialized"}, session)
        assert ack.status == 202, ack.body
        assert _tool_count(post({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}, session)) == 10
        # An active session without the Authorization header is still refused.
        unauthorized = {key: value for key, value in session.items() if key != "Authorization"}
        assert post({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}, unauthorized).status == 401


# Remote access mode: the bearer rule for /mcp and the login token.


def test_blackbox_remote_mode_needs_the_bearer_for_a_foreign_host_only(tmp_path):
    with _daemon(tmp_path, "remote_access = true\n") as instance:
        info = _daemon_json(instance)
        assert "mcp_token" not in info  # mcp_auth is off: the file holds the token, daemon.json does not
        assert info["host"] == "127.0.0.1"
        token = _token(instance)
        assert re.fullmatch(r"[0-9a-f]{64}", token)
        _assert_private(instance.home / "mcp_token")
        assert _initialize(instance).status == 200
        foreign = {"Host": f"daemon.example:{instance.port}"}
        assert _initialize(instance, foreign).status == 401
        assert _initialize(instance, {**foreign, "Authorization": "Bearer wrong"}).status == 401
        # The bearer check passes. The daemon is bound to loopback here, so the Host check answers next.
        assert _initialize(instance, {**foreign, "Authorization": f"Bearer {token}"}).status == 421


def test_blackbox_remote_mode_with_mcp_auth_on_requires_the_bearer_for_a_loopback_client(tmp_path):
    with _daemon(tmp_path, "remote_access = true\nmcp_auth = true\n") as instance:
        assert _initialize(instance).status == 401
        assert _initialize(instance, {"Authorization": f"Bearer {_token(instance)}"}).status == 200


def test_blackbox_remote_access_off_keeps_the_host_check_and_offers_no_login(tmp_path):
    with _daemon(tmp_path) as instance:
        # The Host check answers, not the bearer rule.
        assert _initialize(instance, {"Host": f"rebind.example:{instance.port}"}).status == 421
        assert _initialize(instance).status == 200
        origin = {"Origin": instance.base_url, "X-Refract-Dashboard": "1"}
        login = instance.http_request("POST", "/dashboard/api/login", body={"token": "x"}, headers=origin)
        assert login.status == 404
        assert not (instance.home / "mcp_token").exists()


def test_blackbox_the_mcp_token_logs_a_client_in_and_stays_out_of_the_log(tmp_path):
    with _daemon(tmp_path, "remote_access = true\n") as instance:
        token = _token(instance)
        headers = {"Origin": instance.base_url, "X-Refract-Dashboard": "1"}

        def login(value):
            return instance.http_request("POST", "/dashboard/api/login", body={"token": value}, headers=headers)

        assert login("wrong").status == 401
        accepted = login(token)
        assert accepted.status == 204, accepted.body
        cookie = accepted.headers["set-cookie"].split(";")[0]
        name, session_id = cookie.split("=", 1)
        assert name == "refract_session" and session_id
        assert instance.http_request("GET", "/dashboard/api/targets", headers={"Cookie": cookie}).status == 200
        # A session and the MCP token do not stop the daemon: shutdown takes only the daemon.json token.
        shutdown = instance.http_request(
            "POST", "/dashboard/api/shutdown", body={},
            headers={**headers, "Cookie": cookie, "Authorization": f"Bearer {token}"},
        )
        assert shutdown.status == 401
        logs = _logs(instance)
        assert token not in logs
        assert session_id not in logs
