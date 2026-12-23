"""CLI entrypoint for refract."""

from __future__ import annotations

import argparse
import ipaddress
import json
import os
import shutil
import sys
from collections.abc import Callable, Sequence
from datetime import datetime
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit, urlunsplit
from urllib.request import Request, urlopen

from refract.config import DEFAULT_ASK_TIMEOUT_S, ConfigurationLoadError, DaemonConfig, load_config
from refract.logging_setup import configure as configure_logging
from refract.logging_setup import get_logger, resolve_config

log = get_logger("cli")


_PRUNE_DAYS = 7
_PRUNE_TIMEOUT_S = 300.0
_PRUNE_PATH = "/dashboard/api/workspaces/prune"
_PRUNE_FIELDS = {
    "project_root": str, "board": str, "phase": int, "state": str, "root": str, "board_updated_at": str, "outcome": str,
    "detail": str,
}


def _older_than(value: str) -> int:
    if not (value.isascii() and value.isdigit()):
        raise argparse.ArgumentTypeError(f"{value!r} is not a whole number of days, 0 or more")
    return int(value)


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="refract")
    commands = parser.add_subparsers(dest="command")
    serve = commands.add_parser("serve", help="Run the local MCP daemon")
    serve.add_argument("--host", default=None)
    serve.add_argument("--port", type=int, default=None)
    serve.add_argument("--log-level", choices=("DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"),
                       default=None, help="Override the configured application log level")
    serve.add_argument("--log-file", default=None,
                       help="Override the log path; use '-' to disable file logging")
    commands.add_parser("channel", help="Run the session channel")
    watch = commands.add_parser("watch", help="Monitor job events for the current project")
    watch.add_argument("--path", default=None, help="Path inside the project")
    commands.add_parser("doctor", help="Inspect daemon prerequisites")
    commands.add_parser("status", help="Report whether the daemon is running")
    for name in ("stop", "restart"):
        command = commands.add_parser(name, help=f"{name.capitalize()} the local daemon")
        command.add_argument("--force", action="store_true", help="Stop even when jobs are running")
    service = commands.add_parser("service", help="Run the daemon as a per-user service that starts at login")
    service_commands = service.add_subparsers(dest="service_command", required=True)
    service_install = service_commands.add_parser("install", help="Install the service and start the daemon")
    service_install.add_argument("--dry-run", action="store_true", help="Print the service definition and commands")
    service_uninstall = service_commands.add_parser("uninstall", help="Stop the daemon and remove the service")
    service_uninstall.add_argument("--force", action="store_true", help="Stop even when jobs are running")
    service_uninstall.add_argument("--dry-run", action="store_true", help="Print the commands without running them")
    service_commands.add_parser("status", help="Report whether the service is installed")
    job_option = argparse.ArgumentParser(add_help=False)
    job_option.add_argument("--job", default=None, metavar="ID",
                            help="Host job ID: read the daemon endpoint and the job token file instead of the environment")
    ask = commands.add_parser("ask", parents=[job_option], help="Ask the coordinator during a worker job")
    ask.add_argument("question")
    commands.add_parser("update-steps", parents=[job_option], help="Update progress steps for the current worker job")
    board = commands.add_parser("board", help="Read and post on the plan board during a worker job")
    board_commands = board.add_subparsers(dest="board_command", required=True)
    board_commands.add_parser("prompt", parents=[job_option], help="Print the prompt post of this job's phase")
    board_commands.add_parser("context", parents=[job_option], help="Print the new decision, result, and mention posts for this job")
    board_post = board_commands.add_parser("post", parents=[job_option], help="Post standard input to the board")
    board_post.add_argument("--kind", choices=("note", "message"), required=True)
    board_post.add_argument("--to", default="", help="Comma-separated mentions, such as phase:2,role:review")
    board_commands.add_parser("handoff", parents=[job_option], help="Capture the claimed paths of this phase workspace as a handoff")
    board_pull = board_commands.add_parser("pull", parents=[job_option], help="Write the claimed paths of a dependency handoff into this workspace")
    board_pull.add_argument("--phase", type=int, required=True, metavar="N", help="The dependency phase to pull")
    board_diff = board_commands.add_parser("diff", parents=[job_option], help="Write a patch file and print its path")
    board_diff.add_argument("--phase", type=int, default=None, metavar="N", help="Patch from the base of phase N to its latest handoff")
    workspace = commands.add_parser("workspace", help="Manage the phase workspaces of plan boards")
    workspace_commands = workspace.add_subparsers(dest="workspace_command", required=True)
    prune = workspace_commands.add_parser("prune", help="Remove the workspaces of abandoned plans")
    prune.add_argument(
        "--older-than", type=_older_than, default=_PRUNE_DAYS, metavar="DAYS",
        help=f"Take boards that were last updated at least DAYS days ago (default {_PRUNE_DAYS})",
    )
    prune.add_argument("--yes", action="store_true", help="Remove the workspaces; without it the command only lists them")
    update = commands.add_parser("update", help="Check for Refract updates and print upgrade commands")
    update.add_argument("--check", action="store_true", help="Check for updates and update the cache quietly")
    for name, verb in (("install", "Install"), ("uninstall", "Remove")):
        sub = commands.add_parser(name, help=f"{verb} the Refract plugin for coding-agent hosts")
        sub.add_argument("-p", "--host", dest="hosts", action="append", required=True,
                         metavar="HOST", help="claude or all; comma-separated or repeated")
        sub.add_argument("--scope", choices=("user", "project", "local"), default="user")
        sub.add_argument("--dry-run", action="store_true",
                         help="Print the host commands without running them")
        if name == "install":
            sub.add_argument("--source", default=None,
                             help="Plugin path or URL; default is the GitHub repository")
    stats = commands.add_parser("stats", help="Show local usage analytics")
    stats.add_argument("--days", type=int, choices=(1, 7, 30, 365), default=7)
    stats.add_argument("--json", action="store_true", help="Print the API response as JSON")
    return parser


def _worker_endpoint(command: str, job: str | None) -> tuple[str, str] | None:
    """The ask URL and the token of this worker, or None after a message on standard error.

    With a job ID, the host and port come from daemon.json and the token from the job's token file. Without one, both
    come from the injected environment. No message holds a token.
    """
    if job is None:
        ask_url = os.environ.get("REFRACT_ASK_URL")
        token = os.environ.get("REFRACT_ASK_TOKEN")
        if not ask_url or not token:
            sys.stderr.write(f"refract {command} requires REFRACT_ASK_URL and REFRACT_ASK_TOKEN.\n")
            return None
        return ask_url, token
    from refract import daemon_control, host_tokens
    from refract.config import refract_home

    endpoint = daemon_control.read_daemon_endpoint()
    if endpoint is None:
        sys.stderr.write("The Refract daemon endpoint is unavailable.\n")
        return None
    host = daemon_control.connect_host(endpoint[0]).strip("[]")
    if not _is_loopback_bind(host):
        sys.stderr.write("The Refract daemon host is not loopback.\n")
        return None
    try:
        token = host_tokens.read_token(refract_home(), job)
    except ValueError:
        sys.stderr.write("The job ID is invalid.\n")
        return None
    except OSError:
        sys.stderr.write("The job token file is missing or unreadable.\n")
        return None
    if not token:
        sys.stderr.write("The job token file is empty.\n")
        return None
    return f"http://{daemon_control.netloc(host, endpoint[1])}/ask", token


def _ask(question: str, job: str | None = None) -> int:
    credentials = _worker_endpoint("ask", job)
    if credentials is None:
        return 1
    url, token = credentials
    if not question.strip():
        sys.stderr.write("Question must not be empty.\n")
        return 1
    try:
        timeout_s = int(os.environ.get("REFRACT_ASK_TIMEOUT_S", DEFAULT_ASK_TIMEOUT_S)) + 10
        request = Request(
            url,
            data=json.dumps({"token": token, "question": question}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urlopen(request, timeout=timeout_s) as response:
            answer = json.load(response)["answer"]
        if not isinstance(answer, str):
            raise TypeError("Invalid answer")
    except HTTPError as exc:
        sys.stderr.write(f"Coordinator rejected the question: HTTP {exc.code}.\n")
        return 1
    except (OSError, URLError):
        sys.stderr.write("Coordinator connection failed.\n")
        return 1
    except (ValueError, KeyError, TypeError):
        sys.stderr.write("Coordinator response or ask environment is invalid.\n")
        return 1
    sys.stdout.write(answer + "\n")
    return 0


_STEPS_TIMEOUT_S = 10


def _worker_url(ask_url: str, route: str) -> str:
    parts = urlsplit(ask_url)
    if parts.scheme not in {"http", "https"} or not parts.netloc:
        raise ValueError("Invalid REFRACT_ASK_URL")
    path = parts.path.rstrip("/")
    new_path = path[: -len("/ask")] + route if path.endswith("/ask") else route
    return urlunsplit((parts.scheme, parts.netloc, new_path, "", ""))


def _steps_url(ask_url: str) -> str:
    return _worker_url(ask_url, "/steps")


def _update_steps(job: str | None = None) -> int:
    credentials = _worker_endpoint("update-steps", job)
    if credentials is None:
        return 1
    ask_url, token = credentials
    try:
        url = _steps_url(ask_url)
    except ValueError:
        sys.stderr.write("REFRACT_ASK_URL is invalid.\n")
        return 1
    try:
        raw = sys.stdin.buffer.read()
        payload = json.loads(raw.decode("utf-8"))
    except (OSError, UnicodeDecodeError, ValueError):
        sys.stderr.write("Standard input must be valid UTF-8 JSON.\n")
        return 1
    if not isinstance(payload, dict) or "steps" not in payload:
        sys.stderr.write("Standard input must be a JSON object with a 'steps' key.\n")
        return 1
    try:
        request = Request(
            url,
            data=json.dumps({"token": token, "steps": payload["steps"]}, ensure_ascii=False).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urlopen(request, timeout=_STEPS_TIMEOUT_S) as response:
            response.read()
    except HTTPError as exc:
        try:
            detail = json.loads(exc.read().decode("utf-8", errors="replace")).get("error")
        except (ValueError, AttributeError):
            detail = None
        message = detail if isinstance(detail, str) and detail else f"HTTP {exc.code}"
        if token in message:
            message = f"HTTP {exc.code}"
        sys.stderr.write(f"Failed to update steps: {message}\n")
        return 1
    except (OSError, URLError):
        sys.stderr.write("Coordinator connection failed.\n")
        return 1
    return 0


_BOARD_TIMEOUT_S = 10
_MORE_POSTS = "more posts remain: run refract board context again\n"


def _format_post(post: dict[str, object]) -> str:
    author = post["author_kind"] if post.get("author_job_id") is None else f"job:{post['author_job_id']}"
    mentions = post.get("mentions") or []
    target = f" to {', '.join(str(item) for item in mentions)}" if isinstance(mentions, list) and mentions else ""
    phase = "-" if post.get("phase") is None else post["phase"]
    body = str(post["body"])
    return f"--- post {post['id']} phase {phase} {post['kind']} from {author}{target} at {post['created_at']}\n{body.rstrip()}\n"


def _more(total: int, shown: int) -> str:
    return f", and {total - shown} more" if total > shown else ""


def _format_handoff(reply: dict[str, Any]) -> str:
    output = f"handoff {reply['checkpoint']} post {reply['post']}: {reply['files']} files, {reply['bytes']} bytes\n"
    outside = [str(item) for item in reply["outside_claims"]]
    if outside:
        output += (
            f"changed outside your claims, not in the handoff: {', '.join(outside)}"
            f"{_more(int(reply['outside_claims_total']), len(outside))}\n"
        )
    return output


def _format_pull(reply: dict[str, Any]) -> str:
    written = [str(item) for item in reply["written"]]
    total = int(reply["written_total"])
    output = f"pull phase {reply['pull']['from_phase']} handoff {reply['pull']['checkpoint']}: {total} paths written\n"
    output += "".join(f"  {path}\n" for path in written)
    return output + (f"  and {total - len(written)} more\n" if total > len(written) else "")


def _format_diff(reply: dict[str, Any]) -> str:
    total = int(reply["changed_total"])
    output = f"patch {reply['patch_path']}\n{total} changed paths\n"
    for item in reply["changed"]:
        output += f"  {item['status']} {item['path']}{' (binary)' if item['binary'] else ''}\n"
    return output + (f"  and {total - len(reply['changed'])} more\n" if total > len(reply["changed"]) else "")


def _board(args: argparse.Namespace) -> int:
    credentials = _worker_endpoint("board", args.job)
    if credentials is None:
        return 1
    ask_url, token = credentials
    try:
        url = _worker_url(ask_url, f"/board/{args.board_command}")
    except ValueError:
        sys.stderr.write("REFRACT_ASK_URL is invalid.\n")
        return 1
    payload: dict[str, object] = {"token": token}
    if args.board_command == "post":
        try:
            body = sys.stdin.buffer.read().decode("utf-8")
        except (OSError, UnicodeDecodeError):
            sys.stderr.write("Standard input must be UTF-8 text.\n")
            return 1
        payload.update(kind=args.kind, body=body, mentions=[item.strip() for item in args.to.split(",") if item.strip()])
    if args.board_command in ("pull", "diff") and args.phase is not None:
        payload["phase"] = args.phase
    try:
        request = Request(
            url,
            data=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urlopen(request, timeout=_BOARD_TIMEOUT_S) as response:
            reply = json.load(response)
        if args.board_command == "prompt":
            output = str(reply["post"]["body"]).rstrip() + "\n"
        elif args.board_command == "context":
            output = "".join(_format_post(post) for post in reply["posts"]) + (_MORE_POSTS if reply.get("more") is True else "")
        elif args.board_command == "handoff":
            output = _format_handoff(reply)
        elif args.board_command == "pull":
            output = _format_pull(reply)
        elif args.board_command == "diff":
            output = _format_diff(reply)
        else:
            output = f"post {reply['post']['id']}\n"
    except HTTPError as exc:
        try:
            detail = json.loads(exc.read().decode("utf-8", errors="replace")).get("error")
        except (ValueError, AttributeError):
            detail = None
        message = detail if isinstance(detail, str) and detail and token not in detail else f"HTTP {exc.code}"
        sys.stderr.write(f"Board request failed: {message}\n")
        return 1
    except (OSError, URLError):
        sys.stderr.write("Coordinator connection failed.\n")
        return 1
    except (ValueError, KeyError, TypeError):
        sys.stderr.write("Board response is invalid.\n")
        return 1
    sys.stdout.write(output)
    return 0


def _report_config_error(exc: ValueError) -> None:
    """Write the error text, then its ``config_invalid`` JSON as the last stderr line."""
    sys.stderr.write(f"Configuration error: {exc}\n")
    if isinstance(exc, ConfigurationLoadError):
        sys.stderr.write(json.dumps({"error": exc.payload()}) + "\n")


def _doctor(config: DaemonConfig | None = None) -> int:
    if config is None:
        try:
            config = load_config()
        except ValueError as exc:
            _report_config_error(exc)
            return 1
    configure_logging(config.logging)
    payload, code = doctor_report(config)
    sys.stdout.write(json.dumps(payload, indent=2) + "\n")
    log.info("Prerequisite check completed",
             extra={"event": "doctor.completed", "target_count": len(config.targets)})
    return code


def doctor_report(config: DaemonConfig) -> tuple[dict[str, object], int]:
    """Build the doctor payload and exit code. Writes nothing and does not configure logging."""
    logging_config = resolve_config(config.logging)
    writable_path = config.home
    while not writable_path.exists() and writable_path != writable_path.parent:
        writable_path = writable_path.parent
    home_writable = writable_path.is_dir() and os.access(writable_path, os.W_OK)
    targets = {
        target.id: {
            "backend": target.backend,
            "executable": shutil.which(target.backend) or "",
        }
        for target in config.targets
    }
    payload = {
        "home": config.home.as_posix(),
        "home_writable": home_writable,
        "logging": {
            "level": logging_config.level,
            "file": logging_config.file.as_posix() if logging_config.file else "",
        },
        "targets": targets,
        "profile_issues": [
            {
                "profile": profile,
                "agent": agent or "",
                "loc": ".".join(str(part) for part in issue.loc),
                "message": issue.msg,
            }
            for (profile, agent), issue in config.profile_issues.items()
        ],
    }
    ok = home_writable and all(target["executable"] for target in targets.values()) and not payload["profile_issues"]
    return payload, 0 if ok else 1


def _stop_daemon(
    force: bool, out: Callable[[str], object], *, quiet_missing: bool = False
) -> bool:
    from refract import daemon_control

    info = daemon_control.read_daemon_file()
    if info is None:
        host, port = daemon_control.configured_endpoint()
        if daemon_control.port_open(host, port):
            out("Cannot stop the Refract daemon automatically. Stop it manually.")
            return False
        if not quiet_missing:
            out("Refract daemon is not running.")
        return True

    token, host, port, _pid = info
    raw = daemon_control.post_shutdown(
        token, host, port, daemon_control.SHUTDOWN_POST_TIMEOUT_S, force=force
    )
    if isinstance(raw, bool):
        if not quiet_missing:
            out("Refract daemon is not running.")
        return True
    if isinstance(raw, daemon_control.ShutdownFailure):
        if raw.kind == "http":
            out(f"Failed: the daemon rejected shutdown (HTTP {raw.code}).")
        elif raw.kind == "timeout":
            out("Failed: the shutdown request timed out.")
        else:
            out("Failed: cannot reach the daemon.")
        return False
    reply = daemon_control.shutdown_reply(raw)
    if reply is None:
        out("Failed: the daemon sent an unreadable shutdown reply.")
        return False
    stopping, running, queued = reply
    if not stopping:
        out(f"Refused: {running} running, {queued} queued job(s).")
        return False
    wait_s = daemon_control.FORCED_STOP_WAIT_S if force else daemon_control.STOP_WAIT_S
    if not daemon_control.wait_for_stop(host, port, wait_s, daemon_control.POLL_S):
        out("Failed: the daemon may still be stopping.")
        return False
    if force:
        out(f"Stopped the Refract daemon. Forced stop: {running} running, {queued} queued job(s).")
    else:
        out("Stopped the Refract daemon.")
    return True


def _stop(args: argparse.Namespace) -> int:
    return 0 if _stop_daemon(args.force, print) else 1


def _restart(args: argparse.Namespace) -> int:
    return 0 if restart_daemon(args.force, print) else 1


def start_daemon(out: Callable[[str], object]) -> bool:
    """Start the daemon through its installed service, or else in the background.

    Waits until the daemon answers.
    """
    from refract import daemon_control, service

    try:
        started_by_service = service.start_installed()
    except service.ServiceError as exc:
        log.warning(
            "Service start failed; starting the daemon directly: %s", exc,
            extra={"event": "cli.service_start_failed"},
        )
        started_by_service = False
    try:
        if not started_by_service:
            daemon_control.spawn_serve()
    except OSError:
        out("Failed: could not start the Refract daemon.")
        return False
    host, port = daemon_control.configured_endpoint()
    if not daemon_control.wait_until_answers(
        host, port, daemon_control.START_WAIT_S, daemon_control.POLL_S
    ):
        out("Failed: the Refract daemon did not start in time.")
        return False
    out("Started the Refract daemon.")
    return True


def restart_daemon(force: bool, out: Callable[[str], object]) -> bool:
    return _stop_daemon(force, out, quiet_missing=True) and start_daemon(out)


def _service(args: argparse.Namespace) -> int:
    from refract import daemon_control, service

    return service.run(
        args.service_command,
        out=print,
        dry_run=getattr(args, "dry_run", False),
        force=getattr(args, "force", False),
        daemon_running=lambda: daemon_control.daemon_answers(*daemon_control.configured_endpoint()),
        start=lambda: start_daemon(print),
        stop=lambda force: _stop_daemon(force, print, quiet_missing=True),
    )


def _status() -> int:
    try:
        config = load_config()
    except ValueError as exc:
        sys.stderr.write(f"Configuration error: {exc}\n")
        return 1
    payload, code = status_report(config)
    sys.stdout.write(json.dumps(payload) + "\n")
    return code


def status_report(config: DaemonConfig) -> tuple[dict[str, object], int]:
    """Probe the configured endpoint. Returns the status payload and exit code."""
    from refract.daemon_control import connect_host, netloc, read_daemon_file

    url = f"http://{netloc(connect_host(config.host), config.port)}"
    # Any HTTP reply means the port is served; only a failed connection means stopped.
    try:
        with urlopen(f"{url}/mcp", timeout=2):
            running = True
    except HTTPError:
        running = True
    except (OSError, URLError):
        running = False
    pid = None
    if running:
        try:
            daemon_info = read_daemon_file()
        except (OSError, ValueError):
            daemon_info = None
        if daemon_info is not None:
            _token, host, port, file_pid = daemon_info
            if host == connect_host(config.host) and port == config.port:
                pid = file_pid
    return {"running": running, "url": url, "pid": pid}, 0 if running else 1


def _stats(args: argparse.Namespace) -> int:
    from refract.daemon_control import connect_host, netloc

    try:
        config = load_config()
    except ValueError as exc:
        sys.stderr.write(f"Configuration error: {exc}\n")
        return 1
    offset = datetime.now().astimezone().utcoffset()
    tz_offset_minutes = int(offset.total_seconds() // 60) if offset is not None else 0
    url = (f"http://{netloc(connect_host(config.host), config.port)}/dashboard/api/stats?days={args.days}"
           f"&tz_offset_minutes={tz_offset_minutes}")
    try:
        with urlopen(url, timeout=2) as response:
            raw_body = response.read()
    except HTTPError as exc:
        try:
            api_error = json.loads(exc.read()).get("error", exc.reason)
        except (ValueError, AttributeError):
            api_error = exc.reason
        sys.stderr.write(f"Refract stats request failed: HTTP {exc.code}: {api_error}\n")
        return 1
    except (OSError, URLError):
        sys.stderr.write("Refract daemon is not running.\n")
        return 1
    if args.json:
        sys.stdout.buffer.write(raw_body)
    else:
        try:
            payload = json.loads(raw_body)
        except (ValueError, UnicodeDecodeError):
            sys.stderr.write("Refract stats response contains invalid JSON.\n")
            return 1
        try:
            work = payload["work_delegated"]
            saves = payload["failover_saves"]
            tokens = payload["tokens"]["by_model"]
            new_sessions = payload["new_sessions"]["total"]
            lines = (
                (
                    f"Work delegated ({args.days} days): {sum(work['by_state'].values())} jobs; "
                    f"{work['worker_hours']:.2f} worker hours; "
                    f"{work['success_rate']:.1%} success rate\n"
                ),
                f"Failover saves: {sum(saves[key] for key in ('skipped_targets', 'retries'))}\n",
                f"Tokens by model: {len(tokens)} models\n",
                f"New worker sessions: {new_sessions}\n",
            )
        except (KeyError, TypeError, AttributeError, ValueError):
            sys.stderr.write("Refract stats response has an unexpected shape.\n")
            return 1
        sys.stdout.write("".join(lines))
    return 0


def _prune_entries(raw: bytes) -> list[dict[str, Any]] | None:
    """The workspace entries of a prune reply, or None when the reply has another shape."""
    try:
        reply = json.loads(raw)
    except ValueError:
        return None
    entries = reply.get("workspaces") if isinstance(reply, dict) else None
    if not isinstance(entries, list):
        return None
    for entry in entries:
        if not isinstance(entry, dict) or any(not isinstance(entry.get(name), kind) for name, kind in _PRUNE_FIELDS.items()):
            return None
    return entries


def _plural(count: int, noun: str) -> str:
    return f"{count} {noun}" if count == 1 else f"{count} {noun}s"


def _prune_line(entry: dict[str, Any]) -> str:
    fields = [
        entry["outcome"].replace("_", " "), entry["project_root"], entry["board"], str(entry["phase"]), entry["state"],
        entry["root"], entry["board_updated_at"],
    ]
    return "\t".join([*fields, entry["detail"]] if entry["detail"] else fields)


def _workspace(args: argparse.Namespace) -> int:
    """Run refract workspace prune through the daemon, which owns the database and the workspace locks."""
    from refract import daemon_control

    info = daemon_control.read_daemon_file()
    if info is None:
        sys.stderr.write("The Refract daemon is not running. Start it with refract serve, then run the command again.\n")
        return 1
    token, host, port, _pid = info
    days = args.older_than
    raw = daemon_control.post_json(
        token, host, port, _PRUNE_PATH, {"older_than_days": days, "remove": args.yes}, _PRUNE_TIMEOUT_S,
    )
    if isinstance(raw, daemon_control.ShutdownFailure):
        if raw.kind == "http":
            sys.stderr.write(f"Failed: the daemon rejected the request (HTTP {raw.code}).\n")
        elif raw.kind == "timeout":
            sys.stderr.write("Failed: the request timed out. Run the command again to see which workspaces remain.\n")
        else:
            sys.stderr.write("Cannot reach the Refract daemon. Start it with refract serve, then run the command again.\n")
        return 1
    entries = _prune_entries(raw)
    if entries is None:
        sys.stderr.write("Failed: the daemon sent an unreadable reply.\n")
        return 1
    if not entries:
        sys.stdout.write(
            f"No workspaces to prune. No workspace that is not removed belongs to a board last updated {days} or more days ago.\n"
        )
        return 0
    counts = {outcome: sum(1 for entry in entries if entry["outcome"] == outcome) for outcome in ("would_remove", "removed", "skipped", "blocked")}
    lines = [_prune_line(entry) for entry in entries]
    if args.yes:
        lines.append(
            f"Removed {_plural(counts['removed'], 'workspace')}, skipped {counts['skipped']}, blocked {counts['blocked']}."
        )
    else:
        lines.insert(0, f"{_plural(counts['would_remove'], 'workspace')} would be removed (boards last updated {days} or more days ago).")
        lines.append(
            f"Nothing was removed. Run refract workspace prune --older-than {days} --yes to remove them."
            if counts["would_remove"] else "Nothing was removed."
        )
    sys.stdout.write("\n".join(lines) + "\n")
    return 1 if counts["blocked"] else 0


def _update(args: argparse.Namespace) -> int:
    from refract.updater import run_check, run_update

    return run_check() if args.check else run_update()


def _install(args: argparse.Namespace) -> int:
    from refract.installer import run

    return run(
        args.command,
        args.hosts,
        scope=args.scope,
        source=getattr(args, "source", None),
        dry_run=args.dry_run,
    )


def _logging_overrides(args: argparse.Namespace) -> dict[str, str]:
    overrides = {
        "REFRACT_LOG_LEVEL": getattr(args, "log_level", None),
        "REFRACT_LOG_FILE": getattr(args, "log_file", None),
    }
    return {name: str(value) for name, value in overrides.items() if value is not None}


def _refuse_non_loopback(host: str, remote_access: bool) -> None:
    if not remote_access and not _is_loopback_bind(host):
        sys.stderr.write(
            f"Refusing to bind host {host!r}: a host that is not loopback needs "
            "[daemon].remote_access = true in config.toml.\n"
        )
        raise SystemExit(2)


def _is_loopback_bind(host: str) -> bool:
    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host.strip("[]")).is_loopback
    except ValueError:
        return False


def main(argv: Sequence[str] | None = None) -> None:
    """Run the daemon or inspect local prerequisites."""
    args = _parser().parse_args(argv)
    if args.command == "channel":
        from refract.channel import channel
        raise SystemExit(channel())
    if args.command == "watch":
        from refract.watch import watch

        raise SystemExit(watch(args.path))
    if args.command == "ask":
        raise SystemExit(_ask(args.question, args.job))
    if args.command == "update-steps":
        raise SystemExit(_update_steps(args.job))
    if args.command == "board":
        raise SystemExit(_board(args))
    if args.command == "workspace":
        raise SystemExit(_workspace(args))
    if args.command == "doctor":
        raise SystemExit(_doctor())
    if args.command == "status":
        raise SystemExit(_status())
    if args.command == "stop":
        raise SystemExit(_stop(args))
    if args.command == "restart":
        raise SystemExit(_restart(args))
    if args.command == "service":
        raise SystemExit(_service(args))
    if args.command == "update":
        raise SystemExit(_update(args))
    if args.command in {"install", "uninstall"}:
        raise SystemExit(_install(args))
    if args.command == "stats":
        raise SystemExit(_stats(args))
    if args.command not in {None, "serve"}:
        raise SystemExit(2)
    # Remove REFRACT_TOKEN once at daemon start so child worker processes do not inherit it.
    os.environ.pop("REFRACT_TOKEN", None)
    # Read the Telegram bot token once and keep it in memory, so workers never inherit it.
    from refract.runtime import provide_telegram_token

    provide_telegram_token(os.environ.pop("REFRACT_TELEGRAM_BOT_TOKEN", None))
    logging_overrides = _logging_overrides(args)
    try:
        config = load_config()
    except ValueError as exc:
        _report_config_error(exc)
        raise SystemExit(1) from exc
    # Resolve transport settings locally; MCPServer has no mutable transport config.
    host = args.host if getattr(args, "host", None) is not None else config.host
    port = args.port if getattr(args, "port", None) is not None else config.port
    _refuse_non_loopback(host, config.remote_access)

    # Import after configuration so startup uses the final settings.
    from refract.api.mcp.app import create_application

    log.info(
        "Launching HTTP transport",
        extra={"event": "cli.serve", "host": host, "port": port},
    )
    try:
        import uvicorn

        application = create_application(config, host=host, port=port, logging_overrides=logging_overrides)
        daemon = uvicorn.Server(uvicorn.Config(application, host=host, port=port, timeout_graceful_shutdown=5))
        # The shutdown endpoint asks this server to exit once the runtime is idle.
        application.state.refract_dashboard.request_exit = lambda: setattr(daemon, "should_exit", True)
        daemon.run()
        # Server.run, unlike uvicorn.run, does not signal a failed startup.
        if not daemon.started:
            raise SystemExit(3)
    except KeyboardInterrupt:
        log.info("Shutdown requested", extra={"event": "cli.interrupted"})
    except Exception:
        log.exception("Daemon terminated unexpectedly", extra={"event": "cli.failed"})
        raise

__all__ = ["doctor_report", "main", "restart_daemon", "start_daemon", "status_report"]
