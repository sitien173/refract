"""Behavioral tests for the job monitor."""

from __future__ import annotations

import json
import signal
import types

import pytest

import refract.watch as monitor
from refract.cli import main
from refract.watch import _line, _mention_line


def test_job_events_filter_and_format(tmp_path):
    seen = set()
    job = {"project_root": str(tmp_path), "agent": "builder", "state": "succeeded", "pending_question": None, "result": "secret"}
    assert _line("job-1", job, tmp_path, seen) == 'refract job job-1 builder succeeded: call wait(job_ids=["job-1"], timeout_s=0)'
    assert _line("job-1", job, tmp_path, seen) is None
    assert _line("job-2", {**job, "project_root": str(tmp_path / "other")}, tmp_path, seen) is None
    assert _line("job-3", {**job, "state": "running"}, tmp_path, seen) is None
    assert _line("job-3", {**job, "state": "running", "pending_question": {"text": "secret"}}, tmp_path, seen) == 'refract job job-3 builder running: call wait(job_ids=["job-3"], timeout_s=0)'


def test_running_job_reports_each_question_once(tmp_path):
    seen = set()
    job = {"project_root": str(tmp_path), "agent": "builder", "state": "running", "result": ""}
    first = {**job, "pending_question": {"question_id": "1", "text": "secret"}}
    second = {**job, "pending_question": {"question_id": "2", "text": "other"}}
    expected = 'refract job job-1 builder running: call wait(job_ids=["job-1"], timeout_s=0)'
    assert _line("job-1", first, tmp_path, seen) == expected
    assert _line("job-1", first, tmp_path, seen) is None
    assert _line("job-1", second, tmp_path, seen) == expected
    assert _line("job-1", second, tmp_path, seen) is None
    assert _line("job-1", {**job, "state": "failed", "pending_question": None}, tmp_path, seen) == (
        'refract job job-1 builder failed: call wait(job_ids=["job-1"], timeout_s=0)'
    )


def test_watch_is_silent_when_disabled(monkeypatch, capsys):
    monkeypatch.setenv("REFRACT_DISABLE", "1")
    with pytest.raises(SystemExit) as exc:
        main(["watch"])
    assert exc.value.code == 0
    assert capsys.readouterr().out == ""


def test_watch_stream_reconnects_and_does_not_expose_job_content(monkeypatch, tmp_path, capsys):
    monkeypatch.delenv("REFRACT_DISABLE", raising=False)
    monkeypatch.delenv("REFRACT_JOB_ID", raising=False)
    monkeypatch.setattr(monitor, "project_root", lambda path: tmp_path)
    monkeypatch.setattr(monitor, "read_daemon_file", lambda: ("private-token", "127.0.0.1", 1234, None))
    sleeps = []
    requests = []

    class Response:
        status = 200

        def __iter__(self):
            yield b': connected\n'
            yield b'data: ' + json.dumps({"job_id": "job-1", "kind": "changed"}).encode() + b'\n'
            yield b'data: ' + json.dumps({"job_id": "job-1", "kind": "changed"}).encode() + b'\n'

        def read(self):
            return json.dumps({"project_root": str(tmp_path), "agent": "builder", "state": "failed", "result": "private-result"}).encode()

    class Client:
        def __init__(self, host, port, timeout):
            assert (host, port, timeout) == ("127.0.0.1", 1234, 20)

        def close(self):
            pass

        def request(self, method, path, headers):
            assert method == "GET"
            assert headers["Authorization"] == "Bearer private-token"
            requests.append(path)

        def getresponse(self):
            return Response()

    def sleep(delay):
        sleeps.append(delay)
        if len(sleeps) == 7:
            monitor._stop(signal.SIGTERM, None)

    monkeypatch.setattr(monitor.http.client, "HTTPConnection", Client)
    monkeypatch.setattr(monitor.time, "sleep", sleep)
    assert monitor.watch(str(tmp_path)) == 0
    assert sleeps == [0.5] * 7
    assert len(requests) == 28
    assert capsys.readouterr().out == 'refract job job-1 builder failed: call wait(job_ids=["job-1"], timeout_s=0)\n'


def test_watch_resets_backoff_after_success(monkeypatch, tmp_path):
    monkeypatch.delenv("REFRACT_DISABLE", raising=False)
    monkeypatch.delenv("REFRACT_JOB_ID", raising=False)
    monkeypatch.setattr(monitor, "project_root", lambda path: tmp_path)
    monkeypatch.setattr(monitor, "read_daemon_file", lambda: ("token", "127.0.0.1", 1234, None))
    statuses = iter([503, 503, 200, 404, 503])
    sleeps = []

    class Client:
        def __init__(self, *args, **kwargs):
            pass

        def close(self):
            pass

        def request(self, *args, **kwargs):
            pass

        def getresponse(self):
            return type("Response", (), {"status": next(statuses), "__iter__": lambda self: iter(())})()

    def sleep(delay):
        sleeps.append(delay)
        if len(sleeps) == 4:
            monitor._stop(signal.SIGTERM, None)

    monkeypatch.setattr(monitor.http.client, "HTTPConnection", Client)
    monkeypatch.setattr(monitor.time, "sleep", sleep)
    assert monitor.watch(str(tmp_path)) == 0
    assert sleeps == [0.5, 1, 0.5, 1]


def test_watch_prints_one_line_for_each_post_that_mentions_the_coordinator(monkeypatch, tmp_path, capsys):
    monkeypatch.delenv("REFRACT_DISABLE", raising=False)
    monkeypatch.delenv("REFRACT_JOB_ID", raising=False)
    monkeypatch.setattr(monitor, "project_root", lambda path: tmp_path)
    monkeypatch.setattr(monitor, "read_daemon_file", lambda: ("token", "127.0.0.1", 1234, None))
    mention = {"board": "wave", "id": 5, "phase": 2, "kind": "message", "author": "job:job-1", "head": "Need review\x1b[31m now"}
    replies = iter([
        {"posts": [], "newest": 4},
        {"posts": [mention], "newest": 5},
        {"posts": [], "newest": 5},
    ])
    paths = []

    class Response:
        def __init__(self, path):
            self.path = path
            self.status = 200

        def __iter__(self):
            yield b'data: ' + json.dumps({"job_id": "", "kind": "board"}).encode() + b'\n'
            yield b'data: ' + json.dumps({"job_id": "", "kind": "board"}).encode() + b'\n'

        def read(self):
            return json.dumps(next(replies)).encode()

    class Client:
        def __init__(self, *args, **kwargs):
            self.path = ""

        def close(self):
            pass

        def request(self, method, path, headers):
            self.path = path
            paths.append(path)

        def getresponse(self):
            return Response(self.path)

    def sleep(delay):
        monitor._stop(signal.SIGTERM, None)

    monkeypatch.setattr(monitor.http.client, "HTTPConnection", Client)
    monkeypatch.setattr(monitor.time, "sleep", sleep)
    assert monitor.watch(str(tmp_path)) == 0
    mention_paths = [path for path in paths if path.startswith("/dashboard/api/mentions")]
    assert len(mention_paths) == 3
    assert "after" not in mention_paths[0]
    assert mention_paths[1].endswith("&after=4")
    assert mention_paths[2].endswith("&after=5")
    assert "target=role%3Acoordinator" in mention_paths[0]
    assert capsys.readouterr().out == "board wave post 5 phase 2 from job:job-1 mentions coordinator: Need review[31m now\n"


def test_mention_lines_reject_untrusted_fields():
    post = {"board": "wave", "id": 1, "phase": None, "author": "coordinator", "head": "x" * 200}
    assert _mention_line(post) == "board wave post 1 phase - from coordinator mentions coordinator: " + "x" * 120
    assert _mention_line({**post, "board": "wave\nx"}) is None
    assert _mention_line({**post, "author": "job 1"}) is None
    assert _mention_line({**post, "id": "1"}) is None
    assert _mention_line([]) is None


def test_watch_rejects_untrusted_fields(tmp_path):
    job = {"project_root": str(tmp_path), "agent": "agent\nsecret", "state": "failed"}
    assert _line("job-1", job, tmp_path, set()) is None
    assert _line('job-1"', {**job, "agent": "safe"}, tmp_path, set()) is None


@pytest.mark.parametrize("name", ["REFRACT_DISABLE", "REFRACT_JOB_ID"])
def test_watch_skips_disabled_and_worker_sessions(monkeypatch, capsys, name):
    monkeypatch.setenv(name, "1")
    assert monitor.watch() == 0
    assert capsys.readouterr().out == ""


def test_watch_skips_a_missing_path(monkeypatch, tmp_path, capsys):
    monkeypatch.delenv("REFRACT_DISABLE", raising=False)
    monkeypatch.delenv("REFRACT_JOB_ID", raising=False)
    assert monitor.watch(str(tmp_path / "missing")) == 0
    assert capsys.readouterr().out == ""


def test_watch_follows_a_project_outside_git(monkeypatch, tmp_path, capsys):
    monkeypatch.delenv("REFRACT_DISABLE", raising=False)
    monkeypatch.delenv("REFRACT_JOB_ID", raising=False)
    plain = tmp_path / "plain"
    plain.mkdir()
    monkeypatch.setattr(monitor, "read_daemon_file", lambda: None)
    sleeps = []

    def sleep(delay):
        sleeps.append(delay)
        monitor._stop(signal.SIGTERM, None)

    # Replace only the watch module's clock, so the real Git probe in project_root keeps its own time.sleep.
    monkeypatch.setattr(monitor, "time", types.SimpleNamespace(sleep=sleep))
    assert monitor.watch(str(plain)) == 0
    assert sleeps == [0.5]
    assert capsys.readouterr().out == ""
