#!/usr/bin/env python3
"""PreToolUse (Agent, SendMessage, Skill) and SubagentStop hook: put a host agent on the plan board.

A launch prompt or a message with the line `[refract-job plan=<slug> phase=<N> role=worker|review]`
opens a host job, and the line becomes `Refract job ID: <id>`. The final reply of the agent closes
the job, if it holds a report block.

A marker line in the arguments of a `code-review` Skill call opens a `review` job, and the line becomes
`Refract job ID: <id> (code-review)`. Claude Code joins the arguments into the first user entry of the
forked agent, so any non-empty final reply of that agent closes the job.
The hook approves nothing, prints no token, and always exits 0.
"""

import ipaddress
import json
import os
import re
import sys
import urllib.error
import urllib.request

OPEN_TIMEOUT = 5
CLOSE_TIMEOUT = 5
# The daemon refuses a body of 256 KiB. The margin covers the other fields.
MAX_BODY_BYTES = 250 * 1024
MAX_LINE_BYTES = 4 * 1024 * 1024
CUT_NOTE = "\n[The hook cut this reply to fit the size limit.]"
FORMAT = "[refract-job plan=<slug> phase=<N> role=worker|review]"
MARKER = re.compile(r"\[refract-job plan=([a-z0-9][a-z0-9-]*) phase=([1-9][0-9]{0,3}) role=(worker|review)\]")
JOB_LINE = re.compile(r"^[ \t]*Refract job ID: ([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})[ \t\r]*$", re.M)
# /code-review joins its arguments into one line, so this form counts anywhere in the first user entry.
REVIEW_JOB = re.compile(r"Refract job ID: ([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}) \(code-review\)")
TEAMMATE_ID = re.compile(r"a(.+)-[0-9a-f]{16}")
START_HINT = "Refract did not open the host job, because the daemon is not reachable. Start `refract serve`."


class Refused(Exception):
    """The call must be denied. The message is the reason."""


def loopback_base(host):
    # A daemon that listens on every address also listens on loopback.
    host = {"0.0.0.0": "127.0.0.1", "::": "::1"}.get(host, host)
    if host != "localhost" and not ipaddress.ip_address(host).is_loopback:
        raise ValueError("the daemon address is not loopback")
    return f"[{host}]" if ":" in host else host


def post(path, body, timeout):
    """POST to the daemon with the daemon token. Proxies are off, so the token goes only to the daemon."""
    override = os.environ.get("REFRACT_HOME", "").strip()
    home = os.path.expanduser(override) if override else os.path.join(os.path.expanduser("~"), ".refract")
    with open(os.path.join(home, "daemon.json"), encoding="utf-8") as handle:
        data = json.load(handle)
    host, port, token = data["host"], data["port"], data["ask_token"]
    if not isinstance(host, str) or isinstance(port, bool) or not isinstance(port, int) or not isinstance(token, str):
        raise ValueError("bad daemon.json")
    request = urllib.request.Request(
        f"http://{loopback_base(host)}:{port}{path}",
        data=encode(body),
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
        method="POST",
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=timeout) as response:
        return json.loads(response.read().decode("utf-8"))


def encode(body):
    # No ASCII escapes: they would make a long reply pass the body limit.
    return json.dumps(body, ensure_ascii=False).encode("utf-8", errors="replace")


def find_marker(text):
    """Return (lines, index, match) of the one marker line, or None. Raise Refused for a bad marker."""
    lines = text.split("\n")
    found = [index for index, line in enumerate(lines) if line.startswith("[refract-job")]
    if not found:
        return None
    if len(found) > 1:
        raise Refused(f"Use one Refract marker line only. Format: {FORMAT}")
    match = MARKER.fullmatch(lines[found[0]].rstrip())
    if not match:
        raise Refused(f"The Refract marker line does not parse. Format: {FORMAT}")
    return lines, found[0], match


def agent_name(event, tool_input, role):
    if event["tool_name"] == "Skill":
        return "code-review"
    fallback = f"{role}-subagent"
    if event["tool_name"] == "Agent":
        return tool_input.get("name") or fallback
    to = str(tool_input.get("to", "")).split(" [")[0].split("@")[0]
    transcript = event.get("transcript_path") or ""
    if re.fullmatch(r"[A-Za-z0-9._-]+", to) and transcript.endswith(".jsonl"):
        if os.path.isfile(os.path.join(transcript[: -len(".jsonl")], "subagents", f"agent-{to}.jsonl")):
            teammate = TEAMMATE_ID.fullmatch(to)
            return teammate.group(1) if teammate else fallback
    return to


def open_job(body):
    try:
        return str(post("/host-jobs/open", body, OPEN_TIMEOUT)["job_id"])
    except urllib.error.HTTPError as error:
        try:
            detail = json.loads(error.read().decode("utf-8"))
        except (OSError, ValueError):
            detail = {}
        parts = [detail.get(key) for key in ("error", "recovery")]
        text = " ".join(part for part in parts if isinstance(part, str)) or f"HTTP {error.code}."
        raise Refused(f"Refract did not open the host job. {text}") from None
    except Exception:  # noqa: BLE001 - a marked call never starts without its job
        raise Refused(START_HINT) from None


def pre_tool_use(event):
    """Return the hook output of a marked call, or None."""
    field = {"Agent": "prompt", "SendMessage": "message", "Skill": "args"}.get(event.get("tool_name"))
    if event.get("agent_id") or not field:
        return None
    tool_input = event["tool_input"]
    if event["tool_name"] == "Skill" and tool_input.get("skill") != "code-review":
        return None
    text = tool_input.get(field)
    if not isinstance(text, str):
        return None
    marker = find_marker(text)
    if not marker:
        # Without this, a marker inside a line starts a review with no job.
        if event["tool_name"] == "Skill" and MARKER.search(text):
            raise Refused(f"Put the Refract marker on its own line. Format: {FORMAT}")
        return None
    lines, index, match = marker
    if event["tool_name"] == "SendMessage" and tool_input.get("to") == "*":
        raise Refused(f"A broadcast cannot carry a Refract marker. Send one message to each agent. Format: {FORMAT}")
    plan, phase, role = match.group(1), int(match.group(2)), match.group(3)
    if event["tool_name"] == "Skill" and role != "review":
        raise Refused("A /code-review call takes a Refract marker with role=review only.")
    job_id = open_job({
        "path": event.get("cwd", ""),
        "plan": plan,
        "phase": phase,
        "role": role,
        "agent": agent_name(event, tool_input, role),
        "model": (tool_input.get("model") or "") if event["tool_name"] == "Agent" else "",
        "prompt": text,
        "session_id": event.get("session_id", ""),
        "transcript_path": event.get("transcript_path", ""),
    })
    suffix = " (code-review)" if event["tool_name"] == "Skill" else ""
    lines[index] = f"Refract job ID: {job_id}{suffix}"
    updated = dict(tool_input)
    updated[field] = "\n".join(lines)
    # SendMessage repeats its text in `content`.
    if updated.get("content") == text:
        updated["content"] = updated[field]
    # No permissionDecision: the permission rules of the user still decide.
    return {"hookSpecificOutput": {"hookEventName": "PreToolUse", "updatedInput": updated}}


def entries(path):
    """Yield the user and assistant entries of a transcript, one line in memory at a time."""
    with open(path, "rb") as handle:
        while line := handle.readline(MAX_LINE_BYTES):
            if not line.endswith(b"\n") and len(line) == MAX_LINE_BYTES:
                while (rest := handle.readline(MAX_LINE_BYTES)) and not rest.endswith(b"\n"):
                    pass
                continue
            try:
                entry = json.loads(line)
            except (ValueError, RecursionError):
                continue
            if isinstance(entry, dict) and entry.get("type") in ("user", "assistant"):
                yield entry


def prompt_text(entry):
    """The text of a prompt or message entry. None for a tool result and for text that a tool loaded."""
    if any(key in entry for key in ("toolUseResult", "sourceToolUseID", "sourceToolAssistantUUID")):
        return None
    if entry.get("isCompactSummary") or (entry.get("isMeta") and not entry.get("origin")):
        return None
    return entry_text(entry)


def entry_text(entry):
    """The text of a user entry. None for a tool result."""
    content = (entry.get("message") or {}).get("content")
    if isinstance(content, str):
        return content
    if not isinstance(content, list) or any(block.get("type") == "tool_result" for block in content):
        return None
    return "\n".join(block.get("text", "") for block in content if block.get("type") == "text")


def read_transcript(path):
    """Return the last job ID, whether it is a /code-review job, the closing SubagentHandback report, and the last model."""
    job_id = handback = model = None
    review = False
    first = True
    for entry in entries(path):
        if entry["type"] == "user":
            if first:
                first = False
                # Only /code-review itself marks this entry `isMeta` with no origin. The prompt of a sub-agent that it
                # starts can quote the ID and does not count. Two different IDs mean quoted text, so neither counts.
                meta = entry.get("isMeta") and not entry.get("origin")
                found = set(REVIEW_JOB.findall(entry_text(entry) or "")) if meta else ()
                if len(found) == 1:
                    job_id, review = found.pop(), True
                    continue
            text = prompt_text(entry)
            if text is None:
                continue
            handback = None
            if found := JOB_LINE.findall(text):
                job_id, review = found[-1], False
            continue
        message = entry.get("message") or {}
        if message.get("model") not in (None, "<synthetic>"):
            model = message["model"]
        content = message.get("content")
        for block in content if isinstance(content, list) else []:
            if block.get("type") == "tool_use":
                report = (block.get("input") or {}).get("message")
                handback = report if block.get("name") == "SubagentHandback" else None
    return job_id, review, handback, model


def has_report(reply):
    def line(pattern):
        return re.search(pattern, reply, re.M)

    erp = line(r"^\s*# EXTERNAL RESPONSE\s*$") and line(r"^\s*NEXT:")
    review = line(r"^\s*# CODE QUALITY REVIEW\s*$") and line(r"^\s*(?:- )?\**Status\**:")
    return bool(erp or review)


def fit(body):
    """Cut the reply until the body is below the limit of the daemon."""
    reply = body["result"]
    size = len(encode(body))
    keep = len(reply)
    while size > MAX_BODY_BYTES and keep:
        keep = min(keep - 1, keep * MAX_BODY_BYTES // size)
        body["result"] = reply[:keep] + CUT_NOTE
        size = len(encode(body))
    return body


def subagent_stop(event):
    job_id, review, handback, model = read_transcript(event["agent_transcript_path"])
    reply = handback if isinstance(handback, str) else event.get("last_assistant_message")
    if not job_id or not isinstance(reply, str):
        return
    # The report format of /code-review changes with its effort level, so any text counts.
    if not (reply.strip() if review else has_report(reply)):
        return
    body = {"job_id": job_id, "state": "succeeded", "result": reply, "model": model or event.get("model") or ""}
    # A closed or cancelled job answers invalid_state. The caller ignores each failure.
    post("/host-jobs/close", fit(body), CLOSE_TIMEOUT)


def main():
    """Return the hook output, or None."""
    if os.environ.get("REFRACT_DISABLE", "").lower() in ("1", "true", "yes") or os.environ.get("REFRACT_JOB_ID"):
        return None
    event = json.loads(sys.stdin.buffer.read().decode("utf-8"))
    if event.get("hook_event_name") == "SubagentStop":
        subagent_stop(event)
        return None
    if event.get("hook_event_name") != "PreToolUse":
        return None
    try:
        return pre_tool_use(event)
    except Refused as refused:
        return {"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": str(refused),
        }}


if __name__ == "__main__":
    try:
        output = main()
        if output:
            print(json.dumps(output))
    except BaseException:  # noqa: BLE001 - a failure never blocks an unmarked call
        pass
    sys.exit(0)
