"""Fake backend CLI for tests, used by the claude, pi, and agy stubs.

argv[1] is a JSON config file. argv[2:] are the arguments the backend passed.
The config keys are optional: ``name`` (executable name for the record), ``record``
(path to write argv, stdin, and cwd), ``pid_file`` (path to write this PID),
``raw_hex`` (stdout lines written verbatim from hex, before ``lines``), ``lines``
(stdout lines to print), ``log_text`` (written to the path after ``--log-file``), ``last_message`` (written to the path after ``-o``),
``sleep_s`` (seconds to sleep after printing), ``stderr_lines`` (stderr lines to print),
``ask_question`` (run ``refract ask`` with this question), ``update_steps`` (one or more
JSON payloads piped as UTF-8 bytes to ``refract update-steps``), ``write_files`` (relative path to text,
written under the working directory), ``board_prompt_file`` (path to write the output of ``refract board prompt``),
``board_posts`` (list of ``{kind, body, to}`` sent through ``refract board post``), ``when_prompt_contains``
(marker to config overrides that apply when the prompt holds the marker), ``ready_file`` (path to write
when ready), ``models_lines`` / ``models_stderr_lines`` /
``models_exit_code`` / ``models_sleep_s`` / ``models_crlf`` / ``models_count_file`` (for ``agy models``),
and ``exit_code``.
"""

import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

config = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
argv = sys.argv[2:]
if argv[:1] == ["models"] and any(
    key in config
    for key in (
        "models_lines",
        "models_stderr_lines",
        "models_exit_code",
        "models_sleep_s",
        "models_count_file",
    )
):
    if config.get("models_count_file"):
        count_path = Path(config["models_count_file"])
        current = int(count_path.read_text(encoding="utf-8")) if count_path.exists() else 0
        count_path.write_text(str(current + 1), encoding="utf-8")
    newline = b"\r\n" if config.get("models_crlf") else b"\n"
    for line in config.get("models_lines", []):
        sys.stdout.buffer.write(line.encode("utf-8") + newline)
        sys.stdout.buffer.flush()
    for err_line in config.get("models_stderr_lines", []):
        sys.stderr.buffer.write(err_line.encode("utf-8") + b"\n")
        sys.stderr.buffer.flush()
    if config.get("models_sleep_s"):
        time.sleep(config["models_sleep_s"])
    sys.exit(config.get("models_exit_code", 0))

prompt = sys.stdin.read()
for marker, overrides in config.get("when_prompt_contains", {}).items():
    if marker in prompt or any(marker in arg for arg in argv):
        config.update(overrides)

if config.get("record"):
    Path(config["record"]).write_text(
        json.dumps({"argv": [config.get("name", "claude"), *argv], "stdin": prompt, "cwd": os.getcwd()}),
        encoding="utf-8",
    )
if config.get("pid_file"):
    Path(config["pid_file"]).write_text(str(os.getpid()), encoding="utf-8")
if config.get("log_text") is not None and "--log-file" in argv:
    Path(argv[argv.index("--log-file") + 1]).write_text(config["log_text"], encoding="utf-8")

if config.get("last_message") is not None and "-o" in argv:
    Path(argv[argv.index("-o") + 1]).write_text(config["last_message"], encoding="utf-8")

for hex_line in config.get("raw_hex", []):
    sys.stdout.buffer.write(bytes.fromhex(hex_line) + b"\n")
    sys.stdout.buffer.flush()

for line in config.get("lines", []):
    sys.stdout.buffer.write(line.encode("utf-8") + b"\n")
    sys.stdout.buffer.flush()

for err_line in config.get("stderr_lines", []):
    sys.stderr.buffer.write(err_line.encode("utf-8") + b"\n")
    sys.stderr.buffer.flush()

if config.get("ready_file"):
    Path(config["ready_file"]).write_text("ready\n", encoding="utf-8")

if config.get("update_steps") and "--version" not in argv and "--help" not in argv:
    refract_bin = shutil.which("refract") or "refract"
    raw_calls = config["update_steps"]
    if isinstance(raw_calls, dict):
        calls = [raw_calls]
    elif isinstance(raw_calls, list) and all(
        isinstance(item, dict) and "steps" in item for item in raw_calls
    ):
        calls = raw_calls
    else:
        calls = [{"steps": raw_calls}]
    for payload in calls:
        subprocess.run(
            [refract_bin, "update-steps"],
            input=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
            check=True,
            capture_output=True,
            env=os.environ.copy(),
        )

for relative, text in config.get("write_files", {}).items():
    target = Path(os.getcwd()) / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")

if config.get("board_prompt_file"):
    shown = subprocess.run(
        [shutil.which("refract") or "refract", "board", "prompt"],
        check=True, capture_output=True, env=os.environ.copy(),
    ).stdout
    Path(config["board_prompt_file"]).write_bytes(shown)

for post in config.get("board_posts", []):
    subprocess.run(
        [shutil.which("refract") or "refract", "board", "post", "--kind", post["kind"], "--to", post.get("to", "")],
        input=post["body"].encode("utf-8"), check=True, capture_output=True, env=os.environ.copy(),
    )

if config.get("ask_question"):
    answer = subprocess.run(
        ["refract", "ask", str(config["ask_question"])],
        check=True,
        capture_output=True,
        text=True,
        env=os.environ.copy(),
    ).stdout.strip()
    sys.stdout.buffer.write(answer.encode("utf-8") + b"\n")
    sys.stdout.buffer.flush()

if config.get("sleep_s"):
    time.sleep(config["sleep_s"])

sys.exit(config.get("exit_code", 0))
