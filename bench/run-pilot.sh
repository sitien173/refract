#!/bin/bash
# Uptake pilot for plan layer2-hard-tasks. Run from any directory:
#   bash bench/run-pilot.sh
# Needs CLAUDE_CODE_OAUTH_TOKEN from the benchmark account in the environment.
# The token value never goes on a command line. Steps 2 and 3 run even if an earlier step fails.
set -u
cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1
if [[ -z "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]]; then
    echo "CLAUDE_CODE_OAUTH_TOKEN is not set" >&2
    exit 1
fi
for dir in bench/results/dev/pilot-probe-b bench/results/dev/pilot-t7; do
    if [[ -e "$dir" ]]; then
        echo "$dir exists. Move it away first." >&2
        exit 1
    fi
done
export BENCHFLOW_AGENTS_DIR="$PWD/bench/layer2/agents"
mkdir -p bench/results/dev

echo "== image"
uv run --project server python bench/run.py image || exit 1

echo "== 1. probe in arm B"
bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent arm-b-inline --sandbox docker \
    --jobs-dir bench/results/dev/pilot-probe-b --fresh --retry-attempts 0
echo "probe exit $?"

echo "== 2. t7 in all arms, 2 trials each"
python3 bench/run.py layer2 --trials 2 --task 't7*' --out bench/results/dev/pilot-t7
echo "layer2 exit $?"

echo "== 3. t7 through claude -p with the arm B setup"
docker build -q -t refract-bench-t7 bench/layer2/tasks/t7-tags-feature/environment || exit 1
prompt="$(awk 'BEGIN{n=0} /^---$/{n++; next} n>=2' bench/layer2/tasks/t7-tags-feature/task.md)"
docker run --rm -u node -e HOME=/tmp/home -e CLAUDE_CODE_OAUTH_TOKEN refract-bench-t7 \
    sh -c 'mkdir -p "$HOME" && exec /opt/refract-bench/arm-launch.sh arm-b-inline claude -p "$1" --output-format stream-json --verbose --dangerously-skip-permissions' \
    _ "$prompt" > bench/results/dev/pilot-t7-claude-p.jsonl
echo "claude -p exit $?"

echo "pilot finished"
