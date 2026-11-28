#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
hook="${repo_root}/hooks/refract-session-start.py"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

validate_output() {
    HOOK_OUTPUT="$1" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["HOOK_OUTPUT"])
specific = payload["hookSpecificOutput"]
assert specific["hookEventName"] == "SessionStart"
context = specific["additionalContext"]
assert "Load plugin_refract_refract:using-refract skill" in context
assert "Read plugin_refract_refract:coordinating-multi-model-work skill" in context
assert "the `refract` `list` tool" in context
assert (
    "If no plugin_refract_refract: skills are listed, MCP skills are off for this account. "
    "Tell the user once to read https://github.com/sitien173/refract#enable-mcp-skills."
) in context
assert "Bundled worker contracts" not in context
assert "/shared/" not in context
assert "mcp__" not in context
assert "older than plugin version" not in context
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

mkdir -p "$tmp/repo"
output="$(cd "$tmp/repo" && python3 "$hook")"
validate_output "$output"
test -z "$(ls -A "$tmp/repo")"

plugin_with_spaces="$tmp/plugin root"
mkdir -p "$plugin_with_spaces/hooks"
cp "$hook" "$plugin_with_spaces/hooks/"
output="$(python3 "$plugin_with_spaces/hooks/refract-session-start.py")"
validate_output "$output"

# A running daemon is left alone.
: > "$tmp/calls"
REFRACT_STUB_STATUS=0 python3 "$hook" > /dev/null
test "$(cat "$tmp/calls")" = "status"

# A stopped daemon is started in the background.
: > "$tmp/calls"
output="$(REFRACT_STUB_STATUS=1 python3 "$hook")"
validate_output "$output"
for _ in $(seq 50); do grep -qx serve "$tmp/calls" && break; sleep 0.1; done
test "$(cat "$tmp/calls")" = "$(printf 'status\nserve')"

# REFRACT_DISABLE skips the daemon and tells the agent to ignore Refract.
for value in 1 TRUE yes; do
    : > "$tmp/calls"
    output="$(REFRACT_DISABLE=$value REFRACT_STUB_STATUS=1 python3 "$hook")"
    HOOK_OUTPUT="$output" python3 - <<'PY'
import json
import os

context = json.loads(os.environ["HOOK_OUTPUT"])["hookSpecificOutput"]["additionalContext"]
assert "Refract is disabled for this session" in context
assert "plugin_refract_refract:using-refract" in context
assert "Coordinator" not in context
assert "any tool of the `refract` MCP server" in context
assert "mcp__" not in context
PY
    test ! -s "$tmp/calls"
done
output="$(REFRACT_DISABLE=0 python3 "$hook")"
validate_output "$output"

# Without refract on PATH the context is only the not-installed text.
no_refract_bin="$tmp/no-refract-bin"
mkdir -p "$no_refract_bin"
ln -s "$(command -v python3)" "$no_refract_bin/python3"
output="$(PATH="$no_refract_bin" python3 "$hook")"
HOOK_OUTPUT="$output" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["HOOK_OUTPUT"])
assert "systemMessage" not in payload
context = payload["hookSpecificOutput"]["additionalContext"]
assert context == (
    "<EXTREMELY_IMPORTANT>\n"
    "Refract is not installed: the refract command is not on PATH. Refract skills and tools are unavailable. "
    "Tell the user once to follow the setup steps at https://github.com/sitien173/refract#quick-start.\n"
    "</EXTREMELY_IMPORTANT>"
), context
PY

# An older daemon.json version adds the old daemon text. Equal, newer, invalid, or missing versions do not.
plugin_version="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["version"])' "$repo_root/.claude-plugin/plugin.json")"
daemon_home="$tmp/daemon-home"
seed_cache "$daemon_home" false null 0
check_daemon_text() {
    HOOK_OUTPUT="$1" EXPECTED="$2" PLUGIN_VERSION="$plugin_version" python3 - <<'PY'
import json
import os

context = json.loads(os.environ["HOOK_OUTPUT"])["hookSpecificOutput"]["additionalContext"]
expected = os.environ["EXPECTED"]
text = (
    f"The running Refract daemon is version {expected}, older than plugin version {os.environ['PLUGIN_VERSION']}. "
    "It may not serve the Refract skills. Tell the user once to upgrade the daemon and run refract restart."
)
if expected:
    assert text in context, context
else:
    assert "older than plugin version" not in context, context
PY
}
printf '{"version": "0.9.99"}' > "$daemon_home/daemon.json"
check_daemon_text "$(REFRACT_HOME="$daemon_home" python3 "$hook")" "0.9.99"
for version in "$plugin_version" 99.0.0 3.0 nope; do
    printf '{"version": "%s"}' "$version" > "$daemon_home/daemon.json"
    check_daemon_text "$(REFRACT_HOME="$daemon_home" python3 "$hook")" ""
done
printf '[1]' > "$daemon_home/daemon.json"
check_daemon_text "$(REFRACT_HOME="$daemon_home" python3 "$hook")" ""
rm "$daemon_home/daemon.json"
output="$(REFRACT_HOME="$daemon_home" python3 "$hook")"
validate_output "$output"

# A fresh cache with an update gives the notice and the systemMessage.
check_notice() {
    HOOK_OUTPUT="$1" LABEL="$2" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["HOOK_OUTPUT"])
label = os.environ["LABEL"]
context = payload["hookSpecificOutput"]["additionalContext"]
line = f"{label} is available; run refract update. Tell the user once. Do not run refract update yourself."
assert context.endswith(f"{line}\n</EXTREMELY_IMPORTANT>"), context
assert payload["systemMessage"] == f"{label} is available. Run: refract update", payload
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
seed_cache "$notice_home" true '"2.6.0"' 10
output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
check_notice "$output" "Refract 2.6.0"

# Label rules: valid version, then missing or invalid version.
seed_cache "$notice_home" true null 10
output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
check_notice "$output" "A Refract update"
seed_cache "$notice_home" true '"2.6"' 10
output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
check_notice "$output" "A Refract update"

# Remote text never reaches the output.
for bad in '"2.6.0\n$(touch pwned)"' '"2.6.0;rm -rf /"' '"`id`"'; do
    seed_cache "$notice_home" true "$bad" 10
    output="$(REFRACT_HOME="$notice_home" python3 "$hook")"
    check_notice "$output" "A Refract update"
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
    validate_output "$output"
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
validate_output "$output"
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
validate_output "$output"
spawns_check

# REFRACT_HOME is stripped and expanded like server config.refract_home().
fake_home="$tmp/fake-home"
seed_cache "$fake_home/notice-home" true '"2.6.0"' 10
: > "$tmp/calls"
output="$(HOME="$fake_home" REFRACT_HOME=' ~/notice-home ' python3 "$hook")"
check_notice "$output" "Refract 2.6.0"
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

printf 'session-start tests passed\n'
