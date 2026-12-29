#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
py=python3
"$py" --version >/dev/null 2>&1 || py=python

# The cases replay recorded hook payloads against the debug build of this checkout, or a stub without one.
"$py" - "$repo_root" <<'PY'
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

root = Path(sys.argv[1]).resolve()
checkout = root.parent
fixtures = root / "tests" / "fixtures" / "host-job"
HOOK = root / "hooks" / "refract-host-job.py"
WINDOWS = os.name == "nt"
tmp = Path(tempfile.mkdtemp()).resolve()
home, project, bin_dir = tmp / "refract-home", tmp / "project", tmp / "bin"
for directory in (home, project, bin_dir, tmp / "user"):
    directory.mkdir()
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

# Stubs shadow each worker CLI, so the daemon never calls a real one.
for name in ("claude", "codex", "agy", "pi"):
    if WINDOWS:
        (bin_dir / f"{name}.cmd").write_text("@exit /b 1\n")
    else:
        (bin_dir / name).write_text("#!/bin/sh\nexit 1\n")
        (bin_dir / name).chmod(0o755)

env = {key: value for key, value in os.environ.items() if not key.upper().startswith("REFRACT_")}
env.pop("Path", None)
env.update(
    PATH=os.pathsep.join([str(bin_dir), os.environ["PATH"]]),
    HOME=str(tmp / "user"),
    USERPROFILE=str(tmp / "user"),
    REFRACT_HOME=str(home),
    REFRACT_NO_UPDATE_CHECK="1",
)

with socket.socket() as probe:
    probe.bind(("127.0.0.1", 0))
    port = probe.getsockname()[1]
assert port != 8765
base = f"http://127.0.0.1:{port}"
target = '{ targets = ["stub"], timeout_s = 30 }'
(home / "config.toml").write_text(
    f'schema_version = 4\n\n[daemon]\nhost = "127.0.0.1"\nport = {port}\ndefault_profile = "test"\n\n'
    '[[targets]]\nid = "stub"\nbackend = "claude"\nmodel = "example"\n\n'
    f'[profiles.test]\nadvise = {target}\nworker = {target}\nreview = {target}\n',
    encoding="utf-8",
)
env.update(REFRACT_QUOTA_PROBE="0", REFRACT_DESKTOP_NOTIFICATIONS="0", DO_NOT_TRACK="1",
           REFRACT_TELEGRAM_API_BASE_URL="http://127.0.0.1:1")


def http(path, body=None, headers=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(base + path, data=data, headers=headers or {}, method="GET" if body is None else "POST")
    with opener.open(request, timeout=30) as response:
        return response.read().decode("utf-8")


class Daemon:
    """The real daemon of this checkout."""

    def __init__(self, binary):
        subprocess.run(["git", "init", "-q"], cwd=project, check=True, capture_output=True)
        self.session = {}
        self.log = (tmp / "daemon.log").open("wb")
        self.process = subprocess.Popen(
            [binary, "serve", "--host", "127.0.0.1", "--port", str(port), "--log-file", "-"],
            cwd=tmp, env=env, stdout=self.log, stderr=subprocess.STDOUT,
        )
        deadline = time.monotonic() + 60
        while True:
            assert self.process.poll() is None, (tmp / "daemon.log").read_text(errors="replace")
            try:
                if (home / "daemon.json").is_file():
                    http("/dashboard/api/jobs")
                    break
            except OSError:
                pass
            assert time.monotonic() < deadline, "the daemon did not start"
            time.sleep(0.1)
        self.tool("board_write", path=str(project), slug="wave", op="create", data={"phases": [
            {"number": n, "title": f"Phase {n}", "files": [f"{n}.txt"], "depends_on": []} for n in (1, 2)
        ]})

    def rpc(self, method, params, number=1):
        message = {"jsonrpc": "2.0", "method": method, "params": params}
        if number:
            message["id"] = number
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream", **self.session}
        request = urllib.request.Request(base + "/mcp", data=json.dumps(message).encode(), headers=headers)
        with opener.open(request, timeout=30) as response:
            if session := response.headers.get("mcp-session-id"):
                self.session = {"mcp-session-id": session}
            text = response.read().decode("utf-8")
        if not number:
            return None
        if not text.startswith("{"):
            text = [line[5:] for line in text.splitlines() if line.startswith("data:") and '"id"' in line][-1]
        return json.loads(text)["result"]

    def tool(self, name, **arguments):
        if not self.session:
            client = {"name": "test", "version": "1"}
            self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client})
            self.rpc("notifications/initialized", {}, number=0)
        result = self.rpc("tools/call", {"name": name, "arguments": arguments}, number=2)
        assert not result.get("isError"), result
        return json.loads(result["content"][0]["text"])

    def jobs(self):
        return json.loads(http("/dashboard/api/jobs"))["jobs"]

    def job(self, job_id):
        detail = json.loads(http(f"/dashboard/api/jobs/{job_id}"))
        return detail.get("job", detail)

    def result(self, job_id):
        return json.dumps(self.tool("wait", job_ids=[job_id], timeout_s=0))

    def cancel(self, job_id):
        http(f"/dashboard/api/jobs/{job_id}/cancel", {}, {
            "Origin": base, "X-Refract-Dashboard": "1", "Content-Type": "application/json"})

    def stop(self):
        self.process.kill()
        self.process.wait(timeout=30)
        self.log.close()


class Stub:
    """Just enough of the two routes to check the script without a build."""

    def __init__(self):
        store = self.store = {}

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                status, reply = 200, {}
                if self.headers["Authorization"] != "Bearer stub-token":
                    status, reply = 401, {"error": "Unauthorized"}
                elif self.path == "/host-jobs/open" and body["plan"] == "wave":
                    job_id = str(uuid.uuid4())
                    store[job_id] = {**body, "state": "running", "result": ""}
                    reply = {"job_id": job_id}
                elif self.path == "/host-jobs/open":
                    status, reply = 400, {"error": "Unknown board.", "recovery": "Check the slug."}
                elif store[body["job_id"]]["state"] != "running":
                    status, reply = 409, {"error": "The job is closed.", "code": "invalid_state"}
                else:
                    store[body["job_id"]].update(state=body["state"], result=body["result"], model=body["model"])
                data = json.dumps(reply).encode()
                self.send_response(status)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        self.server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        (home / "daemon.json").write_text(json.dumps({"host": "127.0.0.1", "port": port, "ask_token": "stub-token"}))

    def jobs(self):
        return list(self.store)

    def job(self, job_id):
        return self.store[job_id]

    def result(self, job_id):
        return json.dumps(self.store[job_id]["result"])

    def cancel(self, job_id):
        self.store[job_id]["state"] = "cancelled"

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


session = tmp / "session.jsonl"
session.write_text("")
subagents = tmp / "session" / "subagents"
subagents.mkdir(parents=True)


def event(name):
    data = json.loads((fixtures / name).read_text(encoding="utf-8"))
    data.update(transcript_path=str(session), cwd=str(project))
    return data


def hook(payload, **extra):
    """Run the hook on one event. Return its JSON output, or None."""
    done = subprocess.run(
        [sys.executable, str(HOOK)], input=json.dumps(payload).encode("utf-8"),
        env={**env, **extra}, capture_output=True, timeout=30,
    )
    assert done.returncode == 0 and not done.stderr, (done.returncode, done.stderr)
    text = done.stdout.decode("utf-8")
    if (home / "daemon.json").is_file():
        data = json.loads((home / "daemon.json").read_text())
        for name in ("ask_token", "token"):
            assert not data.get(name) or data[name] not in text, "a token in the output"
    return json.loads(text) if text.strip() else None


def agent_call(prompt, **fields):
    payload = event("pre-agent.json")
    payload["tool_input"].update(prompt=prompt, **fields)
    return payload


def send_call(message, to="example-mate"):
    payload = event("pre-send.json")
    payload["tool_input"].update(message=message, content=message, to=to, recipient=to)
    return payload


def marked(role="worker", phase=1, plan="wave", body="Do the phase."):
    return f"[refract-job plan={plan} phase={phase} role={role}]\n{body}"


def launched(payload):
    """The job ID of a marked call that the hook let through."""
    specific = hook(payload)["hookSpecificOutput"]
    assert specific["hookEventName"] == "PreToolUse" and "permissionDecision" not in specific, specific
    updated, original = specific["updatedInput"], payload["tool_input"]
    field = "prompt" if payload["tool_name"] == "Agent" else "message"
    first, _, tail = updated[field].partition("\n")
    assert first.startswith("Refract job ID: ") and tail == original[field].split("\n", 1)[1], updated
    assert set(updated) == set(original)
    for key in original:
        assert updated[key] == (updated[field] if key in (field, "content") else original[key]), key
    return first.removeprefix("Refract job ID: ")


def denied(payload, *needles):
    specific = hook(payload)["hookSpecificOutput"]
    assert specific["permissionDecision"] == "deny" and "updatedInput" not in specific, specific
    for needle in needles:
        assert needle in specific["permissionDecisionReason"], specific


def stop(transcript, reply, job="", old="", report=""):
    path = tmp / f"{uuid.uuid4()}.jsonl"
    text = (fixtures / transcript).read_text(encoding="utf-8")
    for mark, value in (("__JOB__", job), ("__OLD__", old), ("__REPORT__", report)):
        text = text.replace(mark, json.dumps(value)[1:-1])
    path.write_text(text, encoding="utf-8")
    payload = event("subagent-stop.json")
    payload.update(agent_transcript_path=str(path), last_assistant_message=reply)
    assert hook(payload) is None


def skill_call(args=None, skill="code-review"):
    payload = event("pre-skill.json")
    payload["tool_input"]["skill"] = skill
    if args is not None:
        payload["tool_input"]["args"] = args
    return payload


def reviewing():
    """Open the host job of a marked /code-review call. Return its ID."""
    payload = skill_call()
    specific = hook(payload)["hookSpecificOutput"]
    assert specific["hookEventName"] == "PreToolUse" and "permissionDecision" not in specific, specific
    updated, original = specific["updatedInput"], payload["tool_input"]
    before, line, after = updated["args"].split("\n")
    assert [before, after] == original["args"].split("\n")[::2], updated
    assert line.startswith("Refract job ID: ") and line.endswith(" (code-review)"), line
    assert set(updated) == set(original) and updated["skill"] == "code-review"
    return line.removeprefix("Refract job ID: ").removesuffix(" (code-review)")


def review_stop(mark, reply, later="", meta=True):
    path = tmp / f"{uuid.uuid4()}.jsonl"
    text = (fixtures / "code-review.jsonl").read_text(encoding="utf-8")
    if not meta:
        text = text.replace('"isMeta":true,', "")
    path.write_text(text.replace("__MARK__", mark).replace("__LATER__", later), encoding="utf-8")
    payload = event("code-review-stop.json")
    payload.update(agent_transcript_path=str(path), last_assistant_message=reply)
    assert hook(payload) is None


def inline(job):
    return f"Refract job ID: {job} (code-review)"


def erp(summary):
    return f"# EXTERNAL RESPONSE\nNEXT: TASK_COMPLETE\nSUMMARY: {summary}"


binary = os.environ.get("REFRACT_BIN") or str(checkout / "server-rs" / "target" / "debug" / ("refract.exe" if WINDOWS else "refract"))
real = os.path.isfile(binary)
backend = Daemon(binary) if real else Stub()
try:
    # An unmarked call, a quoted marker, a call of an agent, and a disabled or worker session: no output, no job.
    assert hook(agent_call("Do the phase.")) is None
    assert hook(send_call("Do the fix.")) is None
    assert hook(agent_call("  " + marked())) is None
    assert hook(agent_call("Write `[refract-job plan=wave phase=1 role=worker]` first.")) is None
    assert hook(agent_call("Do the phase.", description=marked())) is None
    assert hook({**agent_call(marked()), "hook_event_name": "PostToolUse"}) is None
    assert hook({**send_call(marked()), "agent_id": "aexample-mate-0123456789abcdef"}) is None
    for extra in ({"REFRACT_DISABLE": "1"}, {"REFRACT_JOB_ID": "job-1"}):
        assert hook(agent_call(marked()), **extra) is None
    assert backend.jobs() == []

    fmt = "[refract-job plan=<slug> phase=<N> role=worker|review]"
    denied(agent_call(marked() + "\n" + marked(phase=2)), fmt)
    denied(agent_call("[refract-job plan=wave phase=one role=worker]\nGo."), fmt)
    denied(send_call(marked(), to="*"), fmt)
    denied(agent_call(marked(plan="absent")), "Refract did not open the host job.")
    assert backend.jobs() == []

    # Two parallel marked launches get two jobs, and each reply lands on its own job.
    ids = {}
    calls = {"one": agent_call(marked(phase=1)), "two": agent_call(marked(phase=2), name="refract-worker-x", model="haiku")}
    threads = [threading.Thread(target=lambda key=key: ids.update({key: launched(calls[key])})) for key in calls]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert len(set(ids.values())) == 2 and len(backend.jobs()) == 2
    assert backend.job(ids["one"])["agent"] == "worker-subagent"
    assert backend.job(ids["two"])["agent"] == "refract-worker-x"
    stop("subagent.jsonl", erp("second reply"), job=ids["two"])
    assert backend.job(ids["one"])["state"] == "running"
    stop("subagent.jsonl", erp("first reply"), job=ids["one"])
    for key, mine, other in (("one", "first reply", "second reply"), ("two", "second reply", "first reply")):
        assert backend.job(ids[key])["state"] == "succeeded"
        text = backend.result(ids[key])
        assert mine in text and other not in text, text
    assert "claude-example-2" in json.dumps(backend.job(ids["one"]))

    # A message names the job after the teammate, also when it is addressed by ID.
    for name in ("a0123456789abcdef", "aexample-mate-0123456789abcdef"):
        (subagents / f"agent-{name}.jsonl").write_text("")
    for to, role, agent in (
        ("example-mate", "worker", "example-mate"),
        ("a0123456789abcdef", "worker", "worker-subagent"),
        ("a0123456789abcdef", "review", "review-subagent"),
        ("aexample-mate-0123456789abcdef", "worker", "example-mate"),
    ):
        assert backend.job(launched(send_call(marked(role), to=to)))["agent"] == agent, to
    assert backend.job(launched(agent_call(marked("review"))))["agent"] == "review-subagent"

    # A stop without a report block leaves the job running. A review block closes it.
    job = launched(agent_call(marked()))
    stop("subagent.jsonl", "I am waiting for the build.", job=job)
    assert backend.job(job)["state"] == "running"
    stop("subagent.jsonl", "# CODE QUALITY REVIEW\n- Status: PASS\n- Findings: none", job=job)
    assert backend.job(job)["state"] == "succeeded"

    # A job ID in a tool result closes nothing.
    job = launched(agent_call(marked()))
    stop("tool-result-only.jsonl", erp("stolen"), job=job)
    assert backend.job(job)["state"] == "running"

    # The newest prompt or message entry names the job, for a sub-agent and for a teammate.
    for transcript in ("subagent-resumed.jsonl", "teammate.jsonl"):
        old, new = launched(agent_call(marked())), launched(send_call(marked()))
        stop(transcript, erp("fix reply"), job=new, old=old)
        assert (backend.job(old)["state"], backend.job(new)["state"]) == ("running", "succeeded"), transcript

    # The report of a closing SubagentHandback call is the reply.
    job = launched(agent_call(marked()))
    stop("handback.jsonl", "Done.", job=job, report=erp("handed back"))
    assert backend.job(job)["state"] == "succeeded" and "handed back" in backend.result(job)

    # A long reply is cut below the body limit.
    job = launched(agent_call(marked()))
    stop("subagent.jsonl", erp("é\n\"" * 200000), job=job)
    assert backend.job(job)["state"] == "succeeded"

    # An unmarked /code-review call and a marked call of another skill give no output and no job.
    count = len(backend.jobs())
    assert hook(skill_call("--include-nits Review the diff.")) is None
    assert hook(skill_call(skill="simplify")) is None
    denied(skill_call(marked("worker")), "role=review")
    denied(skill_call(marked("review") + "\n" + marked("review", phase=2)), fmt)
    denied(skill_call("--include-nits Review it. [refract-job plan=wave phase=1 role=review] No edits."), "own line")
    assert len(backend.jobs()) == count

    # A plain text report and a JSON findings report each close the job with the full text.
    findings = '[\n  {"file": "a.py", "line": 3, "summary": "Example finding."}\n]'
    for report in ("No findings.\nThe change is small.", findings):
        job = reviewing()
        record = backend.job(job)
        assert record["agent"] == "code-review", record
        # The daemon record has no role. The board check below covers it there.
        assert real or record["role"] == "review", record
        for empty in ("", " \n"):
            review_stop(inline(job), empty)
        assert backend.job(job)["state"] == "running"
        review_stop(inline(job), report)
        assert backend.job(job)["state"] == "succeeded"
        assert json.dumps(report)[1:-1] in backend.result(job), backend.result(job)
    if real:
        rows = backend.tool("board_read", path=str(project), slug="wave")
        assert f'"review_job": "{job}"' in json.dumps(rows), rows
        ids = [post["id"] for post in rows["posts"] if post["author_job_id"] == job and post["kind"] == "result"]
        posts = backend.tool("board_read", path=str(project), slug="wave", post_ids=ids)["posts"]
        assert [post["body"] for post in posts] == [findings], posts

    # Without the job ID of the hook, or with two different IDs, a /code-review stop does nothing.
    job, other = reviewing(), reviewing()
    for mark in ("", f"Refract job ID: {job}", f"{inline(job)} {inline(other)}"):
        review_stop(mark, "No findings.")
    assert backend.job(job)["state"] == backend.job(other)["state"] == "running"

    # The inline form counts in the first user entry only.
    review_stop("", "No findings.", later=inline(job))
    assert backend.job(job)["state"] == "running"

    # A sub-agent of the review whose prompt quotes the ID does not close the job.
    review_stop(inline(job), "Partial findings.", meta=False)
    assert backend.job(job)["state"] == "running"

    # A launch prompt with its own job line keeps its job, also when it quotes an inline review ID.
    quoted, job = reviewing(), launched(agent_call(marked()))
    stop("subagent.jsonl", erp("own reply"), job=f"{job}\nSee {inline(quoted)}.")
    assert (backend.job(job)["state"], backend.job(quoted)["state"]) == ("succeeded", "running")

    # A close after a cancel changes nothing.
    cancelled = launched(agent_call(marked()))
    backend.cancel(cancelled)
    stop("subagent.jsonl", erp("late"), job=cancelled)
    assert backend.job(cancelled)["state"] == "cancelled"
finally:
    backend.stop()

# Daemon down: a marked call is denied, an unmarked call starts, and a stop is silent.
denied(agent_call(marked()), "Start `refract serve`")
assert hook(agent_call("Do the phase.")) is None
stop("subagent.jsonl", erp("nobody listens"), job=cancelled)
review_stop(inline(cancelled), "nobody listens")
denied(skill_call(), "Start `refract serve`")
assert hook(skill_call("Review the diff.")) is None
(home / "daemon.json").unlink(missing_ok=True)
denied(send_call(marked()), "Start `refract serve`")

# hooks.json runs the script for both events, within its timeout.
hooks = json.loads((root / "hooks" / "hooks.json").read_text())["hooks"]
(pre,), (stopped,) = hooks["PreToolUse"], hooks["SubagentStop"]
assert pre["matcher"] == "Agent|SendMessage|Skill" and "matcher" not in stopped
for entry in (pre, stopped):
    (command,) = entry["hooks"]
    assert command["timeout"] == 10 and "refract-host-job.py" in command["command"]
done = subprocess.run(
    [shutil.which("bash"), "-c", pre["hooks"][0]["command"]],
    env={**env, "CLAUDE_PLUGIN_ROOT": root.as_posix()},
    input=json.dumps(agent_call(marked())), capture_output=True, text=True, timeout=30,
)
assert done.returncode == 0 and "Start `refract serve`" in done.stdout, (done.stdout, done.stderr)

shutil.rmtree(tmp, ignore_errors=True)
if real:
    print("host-job tests passed (real daemon)")
else:
    print("host-job tests passed (stub server; skipped: daemon job records, roles, and phase rows, no refract build)")
PY
