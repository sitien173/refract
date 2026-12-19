"""Jobs on ssh:// projects end to end through the fake ssh and fake worker CLIs."""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import signal
import sys
from dataclasses import replace
from pathlib import Path

import pytest

from refract.config import TargetConfig
from refract.config.models import RemoteHostConfig
from refract.models import OrchestrationError
from refract.remote import executor as remote_executor
from refract.remote.paths import format_remote_path
from refract.remote.transport import RemoteError, RunControl, run
from refract.runner.planning import target_execution_key
from refract.runner.recovery import recover_interrupted
from refract.runtime import Runtime
from tests.cli_stub import stub_cli
from tests.launchers import install_launcher
from tests.orchestration_helpers import config, repository
from tests.remote.test_supervisor_run import FAKE_TREE, alive, pids_from, wait_for

HOST = "example"
REMOTE = RemoteHostConfig(HOST)
CLAUDE = TargetConfig(id="primary", backend="claude", remote_id=HOST)
CLAUDE_LINES = [
    json.dumps({"type": "assistant", "message": {"id": "m1", "role": "assistant",
                                                  "content": [{"type": "text", "text": "remote done"}]}}),
    json.dumps({"type": "result", "subtype": "success", "is_error": False, "result": "remote done",
                "session_id": "remote-sess-1"}),
]


@pytest.fixture
def ssh_bin(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    bin_dir = tmp_path / "ssh-bin"
    bin_dir.mkdir()
    install_launcher(bin_dir, "ssh", Path(__file__).parents[1] / "fake_ssh.py")
    monkeypatch.setenv("PATH", str(bin_dir) + os.pathsep + os.environ["PATH"])
    return bin_dir


def host_cli(monkeypatch: pytest.MonkeyPatch, tmp_path: Path, executable: str, lines=(), **kwargs) -> None:
    """Install a fake CLI on PATH, where the supervisor on the project host looks for it."""
    stub_cli(monkeypatch, tmp_path, executable, lines, **kwargs)
    monkeypatch.setenv("PATH", str(tmp_path / f"fake-{executable}-bin") + os.pathsep + os.environ["PATH"])


def no_local_launch(monkeypatch: pytest.MonkeyPatch) -> list[RunControl]:
    """Fail on a local capability check and record each remote launch."""

    async def local_check(*args, **kwargs):
        raise AssertionError("a remote project ran a local capability check")

    monkeypatch.setattr("refract.runner.drivers.coding_agent_cli.check", local_check)
    launches: list[RunControl] = []
    original = remote_executor.run

    async def spy(remote, control, *args, **kwargs):
        launches.append(control)
        return await original(remote, control, *args, **kwargs)

    monkeypatch.setattr(remote_executor, "run", spy)
    return launches


async def remote_project(runtime: Runtime, root: Path):
    return await asyncio.to_thread(runtime.resolve_project, format_remote_path(HOST, root.as_posix()))


@pytest.mark.asyncio
async def test_remote_job_runs_on_the_host_and_resumes_its_session(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    record = tmp_path / "record.json"
    host_cli(monkeypatch, tmp_path, "claude", CLAUDE_LINES, record=record)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    await runtime.start()
    launches = no_local_launch(monkeypatch)
    try:
        first = await runtime.submit(project.id, "impl", "first task", session="s1")
        job = await runtime.wait(first.job_id, 30)
        assert job.state == "succeeded", job
        assert job.result.text == "remote done"
        first_call = json.loads(record.read_text(encoding="utf-8"))
        assert Path(first_call["cwd"]).resolve() == root.resolve()
        assert "--resume" not in first_call["argv"]

        second = await runtime.submit(project.id, "impl", "second task", session="s1")
        assert (await runtime.wait(second.job_id, 30)).state == "succeeded"
        second_call = json.loads(record.read_text(encoding="utf-8"))
        assert second_call["argv"][second_call["argv"].index("--resume") + 1] == "remote-sess-1"
        assert [control.attempt_id for control in launches] == [f"{first.job_id}-1", f"{second.job_id}-1"]
        assert all(control.cwd == root.as_posix() for control in launches)
        assert all("REFRACT_ASK_TOKEN" in control.env for control in launches)
        assert not runtime.database.job_record(first.job_id)["pgid"]
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_ssh_failure_before_run_is_transient_replay_safe_and_keyed_by_remote(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    host_cli(monkeypatch, tmp_path, "claude", CLAUDE_LINES)

    async def refused(remote, control, *args, **kwargs):
        raise RemoteError("ssh_failed", "Remote call failed")

    monkeypatch.setattr(remote_executor, "run", refused)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    await runtime.start()
    no_local_launch(monkeypatch)
    try:
        submitted = await runtime.submit(project.id, "impl", "task")
        job = await runtime.wait(submitted.job_id, 30)
        assert job.state == "failed"
        assert job.result.failure_kind == "transient"
        attempt = runtime.database.job_attempts(submitted.job_id)[0]
        assert attempt["replay_safe"] == 1
        assert attempt["failure_kind"] == "transient"
        assert runtime.database.target_health(target_execution_key(CLAUDE))["consecutive_failures"] == 1
        local_twin = target_execution_key(replace(CLAUDE, remote_id=""))
        assert runtime.database.target_health(local_twin)["consecutive_failures"] == 0
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_dropped_connection_after_run_starts_is_not_replay_safe(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    pid_file = tmp_path / "claude.pid"
    worker_script = tmp_path / "slow_claude.py"
    worker_script.write_text(
        "import os, sys, time\n"
        "if '--version' in sys.argv or '--help' in sys.argv:\n"
        "    print('1.0')\n"
        "    sys.exit(0)\n"
        f"open({str(pid_file)!r}, 'w').write(str(os.getpid()))\n"
        "time.sleep(60)\n",
        encoding="utf-8",
    )
    worker_bin = tmp_path / "slow-bin"
    worker_bin.mkdir()
    install_launcher(worker_bin, "claude", worker_script)
    monkeypatch.setenv("PATH", str(worker_bin) + os.pathsep + os.environ["PATH"])
    processes: list[asyncio.subprocess.Process] = []
    original = asyncio.create_subprocess_exec

    async def spawn(*args, **kwargs):
        process = await original(*args, **kwargs)
        if Path(str(args[0])).stem == "ssh":
            processes.append(process)
        return process

    monkeypatch.setattr("refract.remote.transport.asyncio.create_subprocess_exec", spawn)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    await runtime.start()
    no_local_launch(monkeypatch)
    try:
        submitted = await runtime.submit(project.id, "impl", "task")
        assert await wait_for(pid_file.exists, 30)
        worker = int(pid_file.read_text(encoding="utf-8"))
        if os.name == "nt":
            from refract.runner.processes import kill_process_tree

            kill_process_tree(processes[-1].pid)
        else:
            processes[-1].kill()
        job = await runtime.wait(submitted.job_id, 30)
        assert job.state == "failed"
        attempt = runtime.database.job_attempts(submitted.job_id)[0]
        assert attempt["replay_safe"] == 0
        assert attempt["failure_kind"] == "transient"
        assert await wait_for(lambda: not alive(worker))
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_target_is_unavailable_when_the_host_lacks_its_backend(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    system = [os.path.join(os.environ.get("SystemRoot", "C:\\Windows"), "System32")] if os.name == "nt" else []
    git = shutil.which("git")
    assert git is not None
    # The host keeps git, which admission needs to read the project overlay, and lacks claude.
    monkeypatch.setenv("PATH", os.pathsep.join([str(ssh_bin), os.path.dirname(git), *system]))
    await runtime.start()
    try:
        submitted = await runtime.submit(project.id, "impl", "task")
        job = await runtime.wait(submitted.job_id, 30)
        assert job.state == "failed"
        assert "claude is not on PATH on example" in job.result.error
    finally:
        await runtime.close()


@pytest.mark.skipif(os.name == "nt", reason="On Windows the kill-on-close Job Object ends the tree with the supervisor")
@pytest.mark.asyncio
async def test_restart_reaps_remote_attempts_left_running(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    runtime.database.create_job(job_id="job-left", project_id=project.id, agent="impl", profile="balanced",
                                prompt="left", plan_json="{}", session="left")
    runtime.database.start_job("job-left")
    runtime.database.begin_attempt("job-left", "primary", "initial", "", new_session=True)
    remote = RemoteHostConfig(HOST)

    async def on_line(stream: str, text: str) -> None:
        return None

    control = RunControl("job-left-1", (sys.executable, str(FAKE_TREE), str(tmp_path / "pids")), str(tmp_path))
    task = asyncio.create_task(run(remote, control, None, on_line, cancel=None))
    child, grandchild = await pids_from(tmp_path / "pids")
    ps = await asyncio.create_subprocess_exec("ps", "-o", "ppid=", "-p", str(child), stdout=asyncio.subprocess.PIPE)
    os.kill(int((await ps.communicate())[0]), signal.SIGKILL)
    with pytest.raises(RemoteError):
        await asyncio.wait_for(task, 30)
    assert alive(child)

    async def notify(job_id: str) -> None:
        return None

    assert await recover_interrupted(runtime.database, runtime.hub, notify, runtime.config.remote_host) == 1
    assert await wait_for(lambda: not alive(child) and not alive(grandchild))
    runtime.database.close()


@pytest.mark.asyncio
async def test_submission_uses_the_remote_project_config(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    (root / ".refract").mkdir()
    (root / ".refract" / "config.toml").write_text(
        '[profiles.fast]\nextends = "balanced"\n\n[[targets]]\nid = "primary"\nenv = { REMOTE_ONLY = "yes" }\n',
        encoding="utf-8",
    )
    host_cli(monkeypatch, tmp_path, "claude", CLAUDE_LINES)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    await runtime.start()
    launches = no_local_launch(monkeypatch)
    try:
        submitted = await runtime.submit(project.id, "impl", "task", profile="fast")
        job = await runtime.wait(submitted.job_id, 30)
        assert job.state == "succeeded", job
        assert launches[0].env["REMOTE_ONLY"] == "yes"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_open_local_circuit_does_not_block_the_remote_host(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    host_cli(monkeypatch, tmp_path, "claude", CLAUDE_LINES)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    runtime.database._connection.execute(
        "INSERT OR REPLACE INTO target_health(target_id, consecutive_failures, circuit_open_until, cooldown_s, "
        "probe_job_id) VALUES (?, 1, '2999-01-01T00:00:00+00:00', 60, '')",
        (target_execution_key(replace(CLAUDE, remote_id="")),),
    )
    runtime.database._connection.commit()
    await runtime.start()
    no_local_launch(monkeypatch)
    try:
        submitted = await runtime.submit(project.id, "impl", "task")
        assert (await runtime.wait(submitted.job_id, 30)).state == "succeeded"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_lost_launch_acknowledgement_is_reaped_and_not_replay_safe(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    host_cli(monkeypatch, tmp_path, "claude", CLAUDE_LINES)
    reaped: list[str] = []

    async def lost(remote, control, *args, on_launch=None, **kwargs):
        assert on_launch is not None
        on_launch()
        raise RemoteError("connection_lost", "Remote connection was lost")

    async def reap(remote, attempt_id):
        reaped.append(attempt_id)
        return True

    monkeypatch.setattr(remote_executor, "run", lost)
    monkeypatch.setattr(remote_executor, "reap", reap)
    runtime = Runtime(config(tmp_path / "home", (CLAUDE,), (REMOTE,)))
    project = await remote_project(runtime, root)
    await runtime.start()
    no_local_launch(monkeypatch)
    try:
        submitted = await runtime.submit(project.id, "impl", "task")
        job = await runtime.wait(submitted.job_id, 30)
        assert job.state == "failed"
        attempt = runtime.database.job_attempts(submitted.job_id)[0]
        assert attempt["replay_safe"] == 0
        assert reaped[0] == f"{submitted.job_id}-1"
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_remote_project_runs_only_on_its_remote_targets(tmp_path, monkeypatch, ssh_bin):
    root = repository(tmp_path)
    host_cli(monkeypatch, tmp_path, "claude", CLAUDE_LINES)
    local = TargetConfig(id="local", backend="claude")
    runtime = Runtime(config(tmp_path / "home", (local, CLAUDE), (REMOTE,)))
    project = await remote_project(runtime, root)
    await runtime.start()
    launches = no_local_launch(monkeypatch)
    try:
        submitted = await runtime.submit(project.id, "impl", "task")
        assert (await runtime.wait(submitted.job_id, 30)).state == "succeeded"
        assert [row["target"] for row in runtime.database.job_attempts(submitted.job_id)] == ["primary"]
        assert len(launches) == 1
    finally:
        await runtime.close()


@pytest.mark.asyncio
async def test_remote_project_needs_a_target_on_its_remote(tmp_path, ssh_bin):
    root = repository(tmp_path)
    runtime = Runtime(config(tmp_path / "home", (replace(CLAUDE, remote_id=""),), (REMOTE,)))
    project = await remote_project(runtime, root)
    await runtime.start()
    try:
        with pytest.raises(OrchestrationError) as caught:
            await runtime.submit(project.id, "impl", "task")
        assert caught.value.code == "agent_unrouted"
        assert HOST in str(caught.value)
    finally:
        await runtime.close()
