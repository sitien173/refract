#!/bin/sh
# Layer 2 arm launcher. Usage: arm-launch.sh <arm-a-plain|arm-b-inline|arm-c-external> [command...]
# With a command, the script prepares the arm and runs the command instead of claude-agent-acp.
# BenchFlow speaks ACP on stdout. This script prints nothing to stdout before the final exec.
# Messages go to stderr. Tool output goes to a log file.
set -eu

fail() {
    echo "arm-launch: $*" >&2
    exit 70
}

arm="${1:-}"
[ "$#" -gt 0 ] && shift
repo="${REFRACT_BENCH_REPO:-/app}"
claude_dir="$HOME/.claude"
log="${TMPDIR:-/tmp}/arm-launch.log"

case "$arm" in
    arm-a-plain) enabled=false ;;
    arm-b-inline | arm-c-external) enabled=true ;;
    *) fail "unknown arm: $arm" ;;
esac

# refract stays off PATH, except in arm C.
PATH=$(printf '%s' "$PATH" | tr ':' '\n' | grep -v '^/opt/refract-bin$' | paste -sd: -)
export PATH

mkdir -p "$claude_dir"
if [ "$enabled" = true ]; then
    claude plugin marketplace add /opt/refract >>"$log" 2>&1 || fail "marketplace add failed"
    claude plugin install refract@refract >>"$log" 2>&1 || fail "plugin install failed"
fi
python3 - "$claude_dir/settings.json" "$enabled" <<'PY' || fail "cannot write settings.json"
import json
import sys

path, enabled = sys.argv[1], sys.argv[2] == "true"
try:
    with open(path, encoding="utf-8") as handle:
        settings = json.load(handle)
except FileNotFoundError:
    settings = {}
settings.setdefault("enabledPlugins", {})["refract@refract"] = enabled
settings["model"] = "sonnet"
with open(path, "w", encoding="utf-8") as handle:
    json.dump(settings, handle, indent=2)
PY

if [ "$arm" != arm-a-plain ]; then
    git -C "$repo" rev-parse --git-dir >/dev/null 2>&1 || fail "not a git repository: $repo"
    executor=inline
    [ "$arm" = arm-c-external ] && executor=external
    git -C "$repo" config --local refract.executor "$executor" || fail "cannot set refract.executor"
fi

if [ "$arm" = arm-c-external ]; then
    PATH="/opt/refract-bin:$PATH"
    export PATH
    mkdir -p "$HOME/.refract"
    cp /opt/refract/bench/layer2/config/config.toml "$HOME/.refract/config.toml"
    refract serve >"$HOME/.refract/serve.out" 2>&1 </dev/null &
    tries=0
    until refract status >/dev/null 2>&1; do
        tries=$((tries + 1))
        [ "$tries" -le 60 ] || fail "refract daemon did not start"
        sleep 1
    done
fi

export CLAUDE_CODE_EXECUTABLE="${CLAUDE_CODE_EXECUTABLE:-$(command -v claude)}"
[ "$#" -eq 0 ] || exec "$@"
exec claude-agent-acp
