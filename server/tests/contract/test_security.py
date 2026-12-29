"""Contract tests for loopback-only binding and Host/Origin rejection."""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

from tests.contract import conftest as contract_conftest
from tests.contract.conftest import SERVER_DIR, ContractDaemon, write_config
from tests.harness import kill_process_tree, process_group_kwargs, refract_command

# No test of this module runs a worker.
daemon = contract_conftest.workerless_daemon


def _run_cli(argv: list[str], *, env: dict[str, str], timeout_s: float = 10.0) -> subprocess.CompletedProcess[str]:
    """Run a short-lived CLI command and kill its full process tree on timeout or interrupt."""
    proc = subprocess.Popen(
        argv,
        cwd=SERVER_DIR,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        **process_group_kwargs(),
    )
    try:
        stdout, stderr = proc.communicate(timeout=timeout_s)
    except BaseException:
        kill_process_tree(proc.pid)
        proc.wait(timeout=5)
        raise
    return subprocess.CompletedProcess(argv, proc.returncode, stdout, stderr)


def test_serve_refuses_non_loopback_and_removes_allow_remote(tmp_path: Path) -> None:
    """refract serve exits 2 on a host that is not loopback without remote_access, and --allow-remote is removed."""
    home = tmp_path / "home"
    home.mkdir()
    write_config(home, port=8765)
    env = os.environ.copy()
    env["REFRACT_HOME"] = str(home)
    env["DO_NOT_TRACK"] = "1"

    cli_prefix = refract_command()
    help_proc = _run_cli([*cli_prefix, "serve", "--help"], env=env)
    assert help_proc.returncode == 0
    assert "--allow-remote" not in help_proc.stdout

    bad_proc = _run_cli([*cli_prefix, "serve", "--host", "0.0.0.0"], env=env)
    assert bad_proc.returncode == 2
    assert "[daemon].remote_access" in bad_proc.stderr


def test_mcp_rejects_foreign_host_and_origin(daemon: ContractDaemon) -> None:
    """/mcp accepts a valid loopback initialize request and rejects foreign Host or Origin headers."""
    init_body = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "contract-test", "version": "1.0"},
        },
    }
    base_headers = {
        "Host": f"127.0.0.1:{daemon.port}",
        "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
    }

    control = daemon.http_request("POST", "/mcp", body=init_body, headers=base_headers)
    assert control.status == 200

    bad_host = daemon.http_request(
        "POST",
        "/mcp",
        body=init_body,
        headers={**base_headers, "Host": f"evil.example:{daemon.port}"},
    )
    assert 400 <= bad_host.status < 500

    bad_origin = daemon.http_request(
        "POST",
        "/mcp",
        body=init_body,
        headers={**base_headers, "Origin": "https://evil.example"},
    )
    assert 400 <= bad_origin.status < 500
