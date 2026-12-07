#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
hook="${repo_root}/hooks/refract-session-start.py"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

validate_output() {
    HOOK_OUTPUT="$1" EXPECTED_ROOT="$2" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["HOOK_OUTPUT"])
specific = payload["hookSpecificOutput"]
assert specific["hookEventName"] == "SessionStart"
context = specific["additionalContext"]
assert os.environ["EXPECTED_ROOT"] in context
assert "coordinating-work" in context
assert "the `refract` `list` tool" in context
assert "mcp__" not in context
assert "Do not treat" not in context
PY
}

validate_antigravity_output() {
    HOOK_OUTPUT="$1" EXPECTED_ROOT="$2" python3 - <<'PY'
import json
import os
import pathlib

payload = json.loads(os.environ["HOOK_OUTPUT"])
steps = payload["injectSteps"]
assert len(steps) == 1
context = steps[0]["systemMessage"]["systemMessage"]
expected_root = os.environ["EXPECTED_ROOT"]
expected_repo_root = str(pathlib.Path(expected_root).parent)
assert expected_root in context
assert "refract:using-refract" in context
assert "coordinating-work" in context
assert f"reference {expected_root} only to invoke plugin skills" in context
assert f"Do not treat {expected_repo_root} or {expected_root} as a project to work on." in context
assert "the `refract` `list` tool" in context
assert "mcp__" not in context
PY
}

# Stub refract so the hook never touches a real daemon.
mkdir -p "$tmp/bin" "$tmp/refract-home"
cat > "$tmp/bin/refract" <<'SH'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$REFRACT_STUB_LOG"
[ "$1" != update ] || sleep "${REFRACT_STUB_UPDATE_SLEEP:-0}"
[ "$1" != status ] || exit "${REFRACT_STUB_STATUS:-0}"
SH
chmod +x "$tmp/bin/refract"
# Opt-out variables inherited from the caller would hide the behavior under test.
unset REFRACT_DISABLE REFRACT_NO_UPDATE_CHECK REFRACT_JOB_ID
export PATH="$tmp/bin:$PATH" REFRACT_HOME="$tmp/refract-home" REFRACT_STUB_LOG="$tmp/calls"

# seed_cache <home> <available> <version-json> <age-seconds>
seed_cache() {
    mkdir -p "$1"
    python3 - "$@" <<'PY'
import json
import sys
import time

home, available, version, age = sys.argv[1:]
payload = {
    "schema": 1,
    "checked_at": time.time() - float(age),
    "update_available": available == "true",
    "latest_version": json.loads(version),
}
with open(f"{home}/update-check.json", "w") as f:
    json.dump(payload, f)
PY
}
# A fresh cache with no update keeps the daemon-only call log of the cases below.
seed_cache "$REFRACT_HOME" false null 0

validate_pi_output() {
    HOOK_OUTPUT="$1" EXPECTED_ROOT="$2" python3 - <<'PY'
import json
import os

context = json.loads(os.environ["HOOK_OUTPUT"])["hookSpecificOutput"]["additionalContext"]
assert os.environ["EXPECTED_ROOT"] in context
assert "Load using-refract skill" in context
assert "Read coordinating-work skill" in context
assert "the `refract` `list` tool" in context
assert "refract:" not in context
assert "mcp__" not in context
PY
}

mkdir -p "$tmp/repo"
output="$(cd "$tmp/repo" && python3 "$hook")"
validate_output "$output" "$repo_root"
agy_output="$(cd "$tmp/repo" && python3 "$hook" --antigravity)"
validate_antigravity_output "$agy_output" "$repo_root"
pi_output="$(cd "$tmp/repo" && python3 "$hook" --pi)"
validate_pi_output "$pi_output" "$repo_root"
test -z "$(ls -A "$tmp/repo")"

plugin_with_spaces="$tmp/plugin root"
mkdir -p "$plugin_with_spaces/hooks" "$plugin_with_spaces/shared"
cp "$hook" "$plugin_with_spaces/hooks/"
output="$(python3 "$plugin_with_spaces/hooks/refract-session-start.py")"
validate_output "$output" "$plugin_with_spaces"
agy_output="$(python3 "$plugin_with_spaces/hooks/refract-session-start.py" --antigravity)"
validate_antigravity_output "$agy_output" "$plugin_with_spaces"

# A running daemon is left alone.
: > "$tmp/calls"
REFRACT_STUB_STATUS=0 python3 "$hook" > /dev/null
test "$(cat "$tmp/calls")" = "status"

# A stopped daemon is started in the background, for both hook variants.
for flag in "" --antigravity --pi; do
    : > "$tmp/calls"
    output="$(REFRACT_STUB_STATUS=1 python3 "$hook" $flag)"
    case "$flag" in
        --antigravity) validate_antigravity_output "$output" "$repo_root" ;;
        --pi) validate_pi_output "$output" "$repo_root" ;;
        *) validate_output "$output" "$repo_root" ;;
    esac
    for _ in $(seq 50); do grep -qx serve "$tmp/calls" && break; sleep 0.1; done
    test "$(cat "$tmp/calls")" = "$(printf 'status\nserve')"
done

# REFRACT_DISABLE skips the daemon and tells the agent to ignore Refract.
for flag in "" --antigravity --pi; do
    for value in 1 TRUE yes; do
        : > "$tmp/calls"
        output="$(REFRACT_DISABLE=$value REFRACT_STUB_STATUS=1 python3 "$hook" $flag)"
        HOOK_OUTPUT="$output" PI_FLAG="$flag" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["HOOK_OUTPUT"])
if "injectSteps" in payload:
    context = payload["injectSteps"][0]["systemMessage"]["systemMessage"]
else:
    context = payload["hookSpecificOutput"]["additionalContext"]
assert "Refract is disabled for this session" in context
assert "Coordinator" not in context
assert "any tool of the `refract` MCP server" in context
assert "mcp__" not in context
PY
        test ! -s "$tmp/calls"
    done
done
output="$(REFRACT_DISABLE=0 python3 "$hook")"
validate_output "$output" "$repo_root"

# Without refract on PATH the hook still emits its context.
output="$(PATH="$(dirname "$(command -v python3)")" python3 "$hook")"
validate_output "$output" "$repo_root"

# A fresh cache with an update gives the notice: systemMessage in Claude mode only.
check_notice() {
    HOOK_OUTPUT="$1" MODE="$2" LABEL="$3" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["HOOK_OUTPUT"])
mode, label = os.environ["MODE"], os.environ["LABEL"]
if mode == "--antigravity":
    assert len(payload["injectSteps"]) == 1
    context = payload["injectSteps"][0]["systemMessage"]["systemMessage"]
    assert "systemMessage" not in payload
else:
    context = payload["hookSpecificOutput"]["additionalContext"]
line = f"{label} is available; run refract update. Tell the user once. Do not run refract update yourself."
assert context.endswith(f"{line}\n</EXTREMELY_IMPORTANT>"), context
if mode == "":
    assert payload["systemMessage"] == f"{label} is available. Run: refract update", payload
else:
    assert "systemMessage" not in payload
PY
}
check_no_notice() {
    HOOK_OUTPUT="$1" python3 - <<'PY'
import json
import os

out = os.environ["HOOK_OUTPUT"]
payload = json.loads(out)
assert "systemMessage" not in payload
assert "is available" not in out
PY
}

notice_home="$tmp/notice-home"
for flag in "" --antigravity --pi; do
    seed_cache "$notice_home" true '"2.6.0"' 10
    output="$(REFRACT_HOME="$notice_home" python3 "$hook" $flag)"
    check_notice "$output" "$flag" "Refract 2.6.0"
done

# Label rules: valid version, then missing or invalid version.
seed_cache "$notice_home" true null 10
output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
check_notice "$output" "" "A Refract update"
seed_cache "$notice_home" true '"2.6"' 10
output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
check_notice "$output" "" "A Refract update"

# Remote text never reaches the output.
for bad in '"2.6.0\n$(touch pwned)"' '"2.6.0;rm -rf /"' '"`id`"'; do
    seed_cache "$notice_home" true "$bad" 10
    output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
    check_notice "$output" "" "A Refract update"
    case "$output" in *pwned*|*rm\ -rf*|*UPDATE*|*'`id`'*) exit 1 ;; esac
done

# Only a true update_available with schema 1 shows a notice.
seed_cache "$notice_home" false '"2.6.0"' 10
check_no_notice "$(REFRACT_HOME="$notice_home" python3 "$hook")"
echo '{"schema": true, "checked_at": 1e12, "update_available": true, "latest_version": "2.6.0"}' > "$notice_home/update-check.json"
check_no_notice "$(REFRACT_STUB_LOG="$tmp/ignored" REFRACT_HOME="$notice_home" python3 "$hook")"

# Opt-outs suppress the notice and the spawn, even with a stale cache.
for optout in REFRACT_NO_UPDATE_CHECK=1 REFRACT_NO_UPDATE_CHECK=TRUE REFRACT_NO_UPDATE_CHECK=yes REFRACT_JOB_ID=x; do
    seed_cache "$notice_home" true '"2.6.0"' 10
    : > "$tmp/calls"
    output="$(env "$optout" REFRACT_HOME="$notice_home" python3 "$hook")"
    check_no_notice "$output"
    seed_cache "$notice_home" true '"2.6.0"' 100000
    output="$(env "$optout" REFRACT_HOME="$notice_home" python3 "$hook")"
    check_no_notice "$output"
    sleep 0.5
    test "$(cat "$tmp/calls")" = "$(printf 'status\nstatus')"
done

# Corrupt, hostile, and symlinked caches give valid JSON, exit 0, and no notice.
# They also spawn checks; those calls go to a log nothing asserts on.
export REFRACT_STUB_LOG="$tmp/ignored"
printf '{not json' > "$notice_home/update-check.json"
check_no_notice "$(REFRACT_HOME="$notice_home" python3 "$hook")"
printf '\377\376' > "$notice_home/update-check.json"
check_no_notice "$(REFRACT_HOME="$notice_home" python3 "$hook")"
printf '[1]' > "$notice_home/update-check.json"
check_no_notice "$(REFRACT_HOME="$notice_home" python3 "$hook")"
python3 -c 'print("[" * 100000)' > "$notice_home/update-check.json"
check_no_notice "$(REFRACT_HOME="$notice_home" python3 "$hook")"
python3 -c 'print(" " * 70000 + "{}")' > "$notice_home/update-check.json"
check_no_notice "$(REFRACT_HOME="$notice_home" python3 "$hook")"
rm "$notice_home/update-check.json"
mkdir "$notice_home/update-check.json"
check_no_notice "$(REFRACT_HOME="$notice_home" python3 "$hook")"
rmdir "$notice_home/update-check.json"
seed_cache "$tmp/real-cache" true '"2.6.0"' 10
ln -s "$tmp/real-cache/update-check.json" "$notice_home/update-check.json"
check_no_notice "$(REFRACT_HOME="$notice_home" python3 "$hook")"
rm "$notice_home/update-check.json"

export REFRACT_STUB_LOG="$tmp/calls"

# A stale, missing, or unusable cache spawns a detached `update --check`.
spawns_check() {
    for _ in $(seq 50); do grep -qx 'update --check' "$tmp/calls" && return 0; sleep 0.1; done
    return 1
}
for case_name in stale future missing corrupt symlink badtime; do
    rm -rf "$notice_home"
    mkdir -p "$notice_home"
    case "$case_name" in
        stale) seed_cache "$notice_home" false null 90000 ;;
        future) seed_cache "$notice_home" false null -400 ;;
        missing) ;;
        corrupt) printf 'x' > "$notice_home/update-check.json" ;;
        symlink)
            seed_cache "$tmp/real-cache" false null 0
            ln -s "$tmp/real-cache/update-check.json" "$notice_home/update-check.json" ;;
        badtime)
            echo '{"schema": 1, "checked_at": true, "update_available": false}' > "$notice_home/update-check.json" ;;
    esac
    : > "$tmp/calls"
    output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
    validate_output "$output" "$repo_root"
    spawns_check
done

# A huge checked_at counts as stale: exit 0, valid JSON, no notice, and a spawned check.
python3 - "$notice_home" <<'PY'
import sys

with open(f"{sys.argv[1]}/update-check.json", "w") as f:
    f.write('{"schema": 1, "checked_at": 1' + "0" * 400 + ', "update_available": true, "latest_version": "2.6.0"}')
PY
: > "$tmp/calls"
output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
check_no_notice "$output"
validate_output "$output" "$repo_root"
spawns_check

# A fresh cache does not spawn a check.
seed_cache "$notice_home" false null 3600
: > "$tmp/calls"
REFRACT_HOME="$notice_home" python3 "$hook" > /dev/null
sleep 0.5
test "$(cat "$tmp/calls")" = "status"

# A FIFO at the cache path must not block the hook.
fifo_home="$tmp/fifo-home"
mkdir -p "$fifo_home"
mkfifo "$fifo_home/update-check.json"
: > "$tmp/calls"
output="$(REFRACT_HOME="$fifo_home" timeout 5 python3 "$hook")"
check_no_notice "$output"
validate_output "$output" "$repo_root"
spawns_check

# REFRACT_HOME is stripped and expanded like server config.refract_home().
fake_home="$tmp/fake-home"
seed_cache "$fake_home/notice-home" true '"2.6.0"' 10
: > "$tmp/calls"
output="$(HOME="$fake_home" REFRACT_HOME=' ~/notice-home ' python3 "$hook")"
check_notice "$output" "" "Refract 2.6.0"
sleep 0.5
test "$(cat "$tmp/calls")" = "status"

# REFRACT_DISABLE skips the notice and the spawn even with a stale cache that reports an update.
seed_cache "$notice_home" true '"2.6.0"' 100000
: > "$tmp/calls"
output="$(REFRACT_DISABLE=1 REFRACT_HOME="$notice_home" python3 "$hook")"
check_no_notice "$output"
sleep 0.5
test ! -s "$tmp/calls"

# The spawn is detached: the hook returns while `update --check` is still running.
seed_cache "$notice_home" false null 100000
: > "$tmp/calls"
start="$(date +%s%N)"
REFRACT_STUB_UPDATE_SLEEP=3 REFRACT_HOME="$notice_home" python3 "$hook" > /dev/null
elapsed_ms=$(( ($(date +%s%N) - start) / 1000000 ))
test "$elapsed_ms" -lt 2000
spawns_check

# Background spawns (refract serve and refract update --check) use Windows creationflags
# on os.name == "nt" and start_new_session=True on POSIX.
HOOK_PATH="$hook" DETACH_HOME="$tmp/detach-home" python3 - <<'PY'
import contextlib
import io
import json
import os
import runpy
import shutil
import subprocess
import sys
from pathlib import Path

hook_path = os.environ["HOOK_PATH"]
detach_home = Path(os.environ["DETACH_HOME"])
detach_home.mkdir(parents=True, exist_ok=True)


def run_hook_for_platform(os_name: str) -> list[tuple[list[str], dict]]:
    calls: list[tuple[list[str], dict]] = []
    orig_os_name = os.name
    orig_which = shutil.which
    orig_run = subprocess.run
    orig_popen = subprocess.Popen
    orig_argv = sys.argv[:]
    orig_home = os.environ.get("REFRACT_HOME")
    has_group = hasattr(subprocess, "CREATE_NEW_PROCESS_GROUP")
    orig_group = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", None)
    has_detached = hasattr(subprocess, "DETACHED_PROCESS")
    orig_detached = getattr(subprocess, "DETACHED_PROCESS", None)

    class FakeResult:
        returncode = 1

    def fake_which(name, *args, **kwargs):
        return "/fake/refract" if name == "refract" else orig_which(name, *args, **kwargs)

    def fake_run(cmd, *args, **kwargs):
        return FakeResult()

    def fake_popen(cmd, *args, **kwargs):
        calls.append((list(cmd), dict(kwargs)))
        return None

    try:
        os.name = os_name
        if os_name == "nt":
            subprocess.CREATE_NEW_PROCESS_GROUP = 0x200
            subprocess.DETACHED_PROCESS = 0x8
        shutil.which = fake_which
        subprocess.run = fake_run
        subprocess.Popen = fake_popen
        sys.argv = [hook_path]
        os.environ["REFRACT_HOME"] = str(detach_home)
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            runpy.run_path(hook_path, run_name="__main__")
        payload = json.loads(buf.getvalue())
        assert payload["hookSpecificOutput"]["hookEventName"] == "SessionStart"
    finally:
        os.name = orig_os_name
        shutil.which = orig_which
        subprocess.run = orig_run
        subprocess.Popen = orig_popen
        sys.argv = orig_argv
        if orig_home is None:
            os.environ.pop("REFRACT_HOME", None)
        else:
            os.environ["REFRACT_HOME"] = orig_home
        if has_group:
            subprocess.CREATE_NEW_PROCESS_GROUP = orig_group
        elif hasattr(subprocess, "CREATE_NEW_PROCESS_GROUP"):
            delattr(subprocess, "CREATE_NEW_PROCESS_GROUP")
        if has_detached:
            subprocess.DETACHED_PROCESS = orig_detached
        elif hasattr(subprocess, "DETACHED_PROCESS"):
            delattr(subprocess, "DETACHED_PROCESS")
    return calls


nt_calls = run_hook_for_platform("nt")
assert [cmd for cmd, _ in nt_calls] == [
    ["/fake/refract", "serve"],
    ["/fake/refract", "update", "--check"],
], nt_calls
for cmd, kwargs in nt_calls:
    assert kwargs.get("creationflags") == (0x200 | 0x8), (cmd, kwargs)
    assert "start_new_session" not in kwargs, (cmd, kwargs)
    assert kwargs.get("stdin") is subprocess.DEVNULL, (cmd, kwargs)
    assert kwargs.get("stdout") is subprocess.DEVNULL, (cmd, kwargs)
    assert kwargs.get("stderr") is subprocess.DEVNULL, (cmd, kwargs)

posix_calls = run_hook_for_platform("posix")
assert [cmd for cmd, _ in posix_calls] == [
    ["/fake/refract", "serve"],
    ["/fake/refract", "update", "--check"],
], posix_calls
for cmd, kwargs in posix_calls:
    assert kwargs.get("start_new_session") is True, (cmd, kwargs)
    assert "creationflags" not in kwargs, (cmd, kwargs)
    assert kwargs.get("stdin") is subprocess.DEVNULL, (cmd, kwargs)
    assert kwargs.get("stdout") is subprocess.DEVNULL, (cmd, kwargs)
    assert kwargs.get("stderr") is subprocess.DEVNULL, (cmd, kwargs)
PY

# Hook commands in hooks.json and hooks/hooks.json pick python3 when `python3 --version`
# succeeds, else python, and run the hook script once across sh, bash, and zsh.
real_python3="$(command -v python3)"
agy_hook_cmd="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["refract-session-start"]["SessionStart"][0]["command"])' "$repo_root/hooks.json")"
claude_hook_cmd="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["hooks"]["SessionStart"][0]["hooks"][0]["command"])' "$repo_root/hooks/hooks.json")"

py_refract_bin="$tmp/py-refract-bin"
mkdir -p "$py_refract_bin" "$tmp/empty-bin"
cat > "$py_refract_bin/refract" <<'SH'
#!/bin/sh
exit 0
SH
chmod +x "$py_refract_bin/refract"

make_py_wrapper() {
    local dest="$1" label="$2"
    cat > "$dest" <<SH
#!/bin/sh
printf '%s %s\n' "$label" "\$*" >> "\$PY_CALL_LOG"
exec "$real_python3" "\$@"
SH
    chmod +x "$dest"
}

make_stub_py3() {
    local dest="$1"
    cat > "$dest" <<'SH'
#!/bin/sh
printf 'python3 %s\n' "$*" >> "$PY_CALL_LOG"
printf 'Python was not found\n' >&2
exit 1
SH
    chmod +x "$dest"
}

bin_both="$tmp/bin-both"
bin_py_only="$tmp/bin-py-only"
bin_stub="$tmp/bin-stub"
mkdir -p "$bin_both" "$bin_py_only" "$bin_stub"
make_py_wrapper "$bin_both/python3" python3
make_py_wrapper "$bin_both/python" python
make_py_wrapper "$bin_py_only/python" python
make_stub_py3 "$bin_stub/python3"
make_py_wrapper "$bin_stub/python" python

fail_plugin="$tmp/fail-plugin"
mkdir -p "$fail_plugin/hooks"
cat > "$fail_plugin/hooks/refract-session-start.py" <<'PY'
import os, sys
with open(os.environ["FAIL_HOOK_LOG"], "a", encoding="utf-8") as fh:
    fh.write("ran\n")
sys.exit(7)
PY

test_shells=("$(command -v sh)" "$(command -v bash)")
if command -v zsh >/dev/null 2>&1; then
    test_shells+=("$(command -v zsh)")
fi

for sh_bin in "${test_shells[@]}"; do
    # 1. Working python3 + python: picks python3, never calls python.
    : > "$tmp/py.log"
    err_file="$tmp/hook.err"
    output="$(cd "$repo_root" && PATH="$bin_both:$py_refract_bin" PY_CALL_LOG="$tmp/py.log" "$sh_bin" -c "$agy_hook_cmd" 2>"$err_file")"
    test ! -s "$err_file"
    validate_antigravity_output "$output" "$repo_root"
    test "$(wc -l < "$tmp/py.log")" -eq 2
    grep -qx 'python3 --version' "$tmp/py.log"
    ! grep -q '^python ' "$tmp/py.log"

    : > "$tmp/py.log"
    output="$(CLAUDE_PLUGIN_ROOT="$repo_root" PATH="$bin_both:$py_refract_bin" PY_CALL_LOG="$tmp/py.log" "$sh_bin" -c "$claude_hook_cmd" 2>"$err_file")"
    test ! -s "$err_file"
    validate_output "$output" "$repo_root"
    test "$(wc -l < "$tmp/py.log")" -eq 2
    grep -qx 'python3 --version' "$tmp/py.log"
    ! grep -q '^python ' "$tmp/py.log"

    # 2. Only python on PATH: falls back to python cleanly with empty stderr.
    : > "$tmp/py.log"
    output="$(cd "$repo_root" && PATH="$bin_py_only:$py_refract_bin" PY_CALL_LOG="$tmp/py.log" "$sh_bin" -c "$agy_hook_cmd" 2>"$err_file")"
    test ! -s "$err_file"
    validate_antigravity_output "$output" "$repo_root"
    test "$(wc -l < "$tmp/py.log")" -eq 1
    grep -q '^python ' "$tmp/py.log"

    : > "$tmp/py.log"
    output="$(CLAUDE_PLUGIN_ROOT="$plugin_with_spaces" PATH="$bin_py_only:$py_refract_bin" PY_CALL_LOG="$tmp/py.log" "$sh_bin" -c "$claude_hook_cmd" 2>"$err_file")"
    test ! -s "$err_file"
    validate_output "$output" "$plugin_with_spaces"
    test "$(wc -l < "$tmp/py.log")" -eq 1
    grep -q '^python ' "$tmp/py.log"

    # 3. Failing python3 stub (Windows Store alias) + python: falls back to python cleanly.
    : > "$tmp/py.log"
    output="$(cd "$repo_root" && PATH="$bin_stub:$py_refract_bin" PY_CALL_LOG="$tmp/py.log" "$sh_bin" -c "$agy_hook_cmd" 2>"$err_file")"
    test ! -s "$err_file"
    validate_antigravity_output "$output" "$repo_root"
    test "$(wc -l < "$tmp/py.log")" -eq 2
    grep -qx 'python3 --version' "$tmp/py.log"
    grep -q '^python ' "$tmp/py.log"

    : > "$tmp/py.log"
    output="$(CLAUDE_PLUGIN_ROOT="$repo_root" PATH="$bin_stub:$py_refract_bin" PY_CALL_LOG="$tmp/py.log" "$sh_bin" -c "$claude_hook_cmd" 2>"$err_file")"
    test ! -s "$err_file"
    validate_output "$output" "$repo_root"
    test "$(wc -l < "$tmp/py.log")" -eq 2
    grep -qx 'python3 --version' "$tmp/py.log"
    grep -q '^python ' "$tmp/py.log"

    # 4. Failing hook script runs ONCE via python3 and never falls back to python.
    : > "$tmp/py.log"
    : > "$tmp/fail.log"
    rc=0
    (cd "$fail_plugin" && PATH="$bin_both:$py_refract_bin" PY_CALL_LOG="$tmp/py.log" FAIL_HOOK_LOG="$tmp/fail.log" "$sh_bin" -c "$agy_hook_cmd") || rc=$?
    test "$rc" -eq 7
    test "$(wc -l < "$tmp/fail.log")" -eq 1
    ! grep -q '^python ' "$tmp/py.log"

    : > "$tmp/py.log"
    : > "$tmp/fail.log"
    rc=0
    (CLAUDE_PLUGIN_ROOT="$fail_plugin" PATH="$bin_both:$py_refract_bin" PY_CALL_LOG="$tmp/py.log" FAIL_HOOK_LOG="$tmp/fail.log" "$sh_bin" -c "$claude_hook_cmd") || rc=$?
    test "$rc" -eq 7
    test "$(wc -l < "$tmp/fail.log")" -eq 1
    ! grep -q '^python ' "$tmp/py.log"

    # 5. Neither python3 nor python on PATH: fails once with non-zero status.
    rc=0
    (cd "$repo_root" && PATH="$tmp/empty-bin" "$sh_bin" -c "$agy_hook_cmd" 2>/dev/null) || rc=$?
    test "$rc" -eq 127
    rc=0
    (CLAUDE_PLUGIN_ROOT="$repo_root" PATH="$tmp/empty-bin" "$sh_bin" -c "$claude_hook_cmd" 2>/dev/null) || rc=$?
    test "$rc" -eq 127
done

# Pi extension interpreter pick: runs when Node supports TypeScript stripping.
if command -v node >/dev/null 2>&1; then
    node_ts_supported=0
    node_ts_flags=()
    if node -e 'const x: number = 1; void x;' >/dev/null 2>&1; then
        node_ts_supported=1
    elif node --experimental-strip-types -e 'const x: number = 1; void x;' >/dev/null 2>&1; then
        node_ts_supported=1
        node_ts_flags=(--experimental-strip-types)
    fi
    if [ "$node_ts_supported" -eq 1 ]; then
        mkdir -p "$fail_plugin/pi/extensions"
        cp "$repo_root/pi/extensions/refract.ts" "$fail_plugin/pi/extensions/refract.ts"
        token_home="$tmp/pi-token-home"
        seed_cache "$token_home" false null 0
        printf 'tok$123\n' > "$token_home/mcp_token"

        REPO_ROOT="$repo_root" \
        FAIL_PLUGIN="$fail_plugin" \
        BIN_BOTH="$bin_both:$py_refract_bin" \
        BIN_PY_ONLY="$bin_py_only:$py_refract_bin" \
        BIN_STUB="$bin_stub:$py_refract_bin" \
        EMPTY_BIN="$tmp/empty-bin" \
        PY_LOG="$tmp/pi-py.log" \
        FAIL_LOG="$tmp/pi-fail.log" \
        TOKEN_HOME="$token_home" \
        node --disable-warning=MODULE_TYPELESS_PACKAGE_JSON "${node_ts_flags[@]}" --input-type=module - <<'JS'
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const { default: refract } = await import(
  pathToFileURL(resolve(process.env.REPO_ROOT, "pi/extensions/refract.ts")).href
);
const { default: refractFail } = await import(
  pathToFileURL(resolve(process.env.FAIL_PLUGIN, "pi/extensions/refract.ts")).href
);

function runExtension(extFn, { pathEnv, refractHome, extraEnv = {} }) {
  const handlers = {};
  const registered = [];
  const pi = {
    registerFlag() {},
    getFlag() { return false; },
    on(event, fn) { handlers[event] = fn; },
    registerMcpServer(name, cfg) { registered.push({ name, cfg }); },
  };
  const saved = {
    PATH: process.env.PATH,
    REFRACT_HOME: process.env.REFRACT_HOME,
    PY_CALL_LOG: process.env.PY_CALL_LOG,
    FAIL_HOOK_LOG: process.env.FAIL_HOOK_LOG,
    REFRACT_TOKEN: process.env.REFRACT_TOKEN,
    REFRACT_DISABLE: process.env.REFRACT_DISABLE,
  };
  try {
    process.env.PATH = pathEnv;
    process.env.REFRACT_HOME = refractHome;
    process.env.PY_CALL_LOG = process.env.PY_LOG;
    process.env.FAIL_HOOK_LOG = process.env.FAIL_LOG;
    delete process.env.REFRACT_TOKEN;
    delete process.env.REFRACT_DISABLE;
    for (const [k, v] of Object.entries(extraEnv)) process.env[k] = v;
    extFn(pi);
    handlers.session_start();
    const promptResult = handlers.before_agent_start({ systemPrompt: "BASE" });
    return { registered, promptResult };
  } finally {
    for (const [k, v] of Object.entries(saved)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  }
}

const pyLog = process.env.PY_LOG;
const failLog = process.env.FAIL_LOG;
const tokenHome = process.env.TOKEN_HOME;

// 1. Working python3 + python: uses python3, preserves Phase 4 token header escaping.
writeFileSync(pyLog, "");
let res = runExtension(refract, { pathEnv: process.env.BIN_BOTH, refractHome: tokenHome });
assert.equal(res.registered.length, 1);
assert.equal(res.registered[0].cfg.headers?.Authorization, "Bearer tok$$123");
assert.match(res.promptResult.systemPrompt, /Load using-refract skill/);
let lines = readFileSync(pyLog, "utf8").trim().split("\n");
assert.equal(lines.length, 2);
assert.equal(lines[0], "python3 --version");
assert.ok(lines[1].startsWith("python3 "));

// 2. Only python on PATH (ENOENT on python3): falls back to python.
writeFileSync(pyLog, "");
res = runExtension(refract, { pathEnv: process.env.BIN_PY_ONLY, refractHome: tokenHome });
assert.equal(res.registered.length, 1);
assert.match(res.promptResult.systemPrompt, /Load using-refract skill/);
lines = readFileSync(pyLog, "utf8").trim().split("\n");
assert.equal(lines.length, 1);
assert.ok(lines[0].startsWith("python "));

// 3. Failing python3 stub + python: falls back to python.
writeFileSync(pyLog, "");
res = runExtension(refract, { pathEnv: process.env.BIN_STUB, refractHome: tokenHome });
assert.equal(res.registered.length, 1);
assert.match(res.promptResult.systemPrompt, /Load using-refract skill/);
lines = readFileSync(pyLog, "utf8").trim().split("\n");
assert.equal(lines.length, 2);
assert.equal(lines[0], "python3 --version");
assert.ok(lines[1].startsWith("python "));

// 4. Failing hook script: throws once from python3, never falls back to python.
writeFileSync(pyLog, "");
writeFileSync(failLog, "");
assert.throws(
  () => runExtension(refractFail, { pathEnv: process.env.BIN_BOTH, refractHome: tokenHome }),
  (err) => err && err.status === 7,
);
assert.equal(readFileSync(failLog, "utf8").trim().split("\n").length, 1);
lines = readFileSync(pyLog, "utf8").trim().split("\n");
assert.equal(lines.length, 2);
assert.equal(lines[0], "python3 --version");
assert.ok(lines[1].startsWith("python3 "));

// 5. Neither python3 nor python on PATH: throws ENOENT once.
assert.throws(
  () => runExtension(refract, { pathEnv: process.env.EMPTY_BIN, refractHome: tokenHome }),
  (err) => err && err.code === "ENOENT",
);
JS
    fi
fi

printf 'session-start tests passed\n'
