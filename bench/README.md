# Refract skill benchmark

Internal regression benchmark for the Refract plugin skills. It is not published.

Layer 1 runs `claude plugin eval` cases on a staged copy of `plugin/`. Layer 2 runs BenchFlow tasks in local Docker across 3 arms.

```bash
python3 bench/run.py layer1 [--runs N] [--case GLOB] [--baseline PATH] [--out DIR]
python3 bench/run.py layer2 [--trials N] [--task GLOB] [--baseline PATH] [--out DIR]
python3 bench/run.py all [--runs N] [--case GLOB] [--trials N] [--task GLOB] [--baseline PATH] [--out DIR]
```

`--trials` defaults to 3. `all` runs Layer 1, then Layer 2, into one `summary.json`. Layer 2 section: see "Layer 2" below.

The runner lint covers `bench/` without `bench/layer2/tasks/`, which holds task content, not runner code. Run `ruff check` and `ruff format --check` with `--extend-exclude bench/layer2/tasks`.

Exit codes: 0 no flag, 1 at least one flag, 2 a prerequisite is missing or a run stopped early, 3 the secret scan found a match.

The `--out` directory must not exist, or it must be an empty directory. A symlink or a non-empty directory is rejected with exit 2, and the command changes nothing in it. Every file below `--out` was therefore created by this run: `layer1.log`, `layer1.json`, `summary.json`, and any file that `claude plugin eval` wrote there. The secret scan covers all of them, after a successful run and after a run that stopped early. It deletes each matching file and returns 3. The command prints only fixed reasons. It never prints log text or the `partialReason` value from the result.

`claude` is resolved on the original `PATH`, before `refract` directories are removed, and is started by its absolute path. A result with no cases, or a case with no `with` runs, stops the run with exit 2. The baseline file is checked for the summary shape before the run.

## Layer 1 case format

Sources:

- `[doc]`: <https://code.claude.com/docs/en/plugin-evals>, read 2026-12-14.
- `[help]`: `claude plugin eval --help` and `claude plugin eval init --help`, Claude Code 2.1.340.
- `[init]`: output of `claude plugin eval init --bare demo`, run in a temp directory outside this repository, Claude Code 2.1.340.
- `[file]`: a real `aggregate-result.json` from an earlier run of another plugin, read from disk. No model call was made for this phase.

### Case directory

A directory under the eval directory is a case when it holds `prompt.md` or `case.yaml`. A case needs at least one grader, or it fails to load. `[doc]`

```text
evals/<case>/
  prompt.md          frontmatter: run fields. body: the prompt.
  case.yaml          optional: context.* fields. needs schema_version and name.
  graders/<name>.md  one grader per file. frontmatter: type and options.
  <scaffold script>  optional: named by context.scaffold_script
```

The eval directory is `evals/` unless `--eval-dir` or `experimental.evals` in the manifest says otherwise. `run.py` copies `bench/layer1/cases/` into the staged plugin as `evals/`. `[doc]`

### prompt.md frontmatter

An unknown key is an error. `[doc]`

| Key | Default | Meaning |
|---|---|---|
| `schema_version` | `"1.1"` | Set for the case. |
| `name` | directory name | Case name. `--case` globs match it. |
| `description`, `expected_outcome` | none | For humans. |
| `tags` | `[]` | Filter with `--tag`. |
| `plugins` | nearest plugin | Plugin directories under test. |
| `runs` | 3 | Runs per arm, 1 to 50. `--runs` overrides it. |
| `model` | session default | Model for the agent. `--model` overrides it. |
| `max_turns` | 10 | Turn cap, up to 200. |
| `timeout_seconds` | 300 | Wall-clock cap per run, up to 3600. |
| `allowed_tools` | `[]` | Read-only tools to pre-approve: `Read`, `Glob`, `Grep`, `Skill`, `Agent`, `TodoWrite`, task tools. |
| `disallowed_tools` | none | Built-in tools to remove for this case. |
| `append_system_prompt` | none | Text added to the system prompt. |
| `env` | `{}` | Keys must match `EVAL_[A-Z0-9_]*`. |

The blank template from `init --bare` has `max_turns: 10` and `allowed_tools: [Read, Glob, Grep, Skill]`, and a grader with `type: llm` and `weight: 1`. `[init]`

### Scaffold field

- Field: `context.scaffold_script` in `case.yaml`. `[doc]`
- Value: the name of a Bash script in the case directory. `[doc]`
- When it runs: before the agent starts, in the empty workspace, and only with `--scaffold`. `[doc]`
- Environment: the shell `PATH`, `HOME` set to the run temp home, `TMPDIR`, and constants such as `TERM=dumb`. `EVAL_*` variables are not passed. `[doc]`
- Limits: 120 seconds. A non-zero exit scores the run 0 with a `scaffold failed` error. `[doc]`
- Use: files and git state only. Project configuration that the script writes is not loaded. `[doc]`
- Flag: `--scaffold` runs author-supplied Bash as the current user. `[help]`

`case.yaml` form used here:

```yaml
schema_version: "1.1"
name: l1-05-plan-with-design
context:
  scaffold_script: scaffold.sh
```

### Grader types

A grader file takes `type`, `weight` (default 1), and `arm` (`with-only` or `both`). There are no custom-code graders. `[doc]`

| Type | Options | Passes when | Cost |
|---|---|---|---|
| `regex` | `pattern`, `flags`, `match`, `target` | The JavaScript regex is found in the target. `match: not_contains` requires absence. `match: "count:N"` requires N matches. | free |
| `tool_used` | `tool`, `input_match`, `min`, `max` | The count of matching calls is between `min` (default 1) and `max`. `min: 0` with `max: 0` requires no call. | free |
| `tool_order` | `before`, `after` | Both tools were called and the first `before` call precedes the first `after` call. | free |
| `file_exists` | `path`, `exists` | A file that the agent created matches the glob. `exists: false` requires none. Files from the scaffold do not count. | free |
| `llm` | `criteria`, `focus` | A judge votes PASS in 2 of 3 votes. The file body is the criteria. | judge calls |
| `baseline` | `baseline_file`, `criteria` | A judge finds the run at least as good as a reference transcript. | judge calls |

`target` and `focus` take `last_message` (default), `trace`, `files`, `mock_calls`, or `{ source: file, path: <path> }`. The trace is JSON with one message per line. `regex` sees all messages. An `llm` judge sees the first 12 and the last 12. `[doc]`

### With-only graders

With the default `--ablation with-without`, a case runs a with-plugin arm and a no-plugin arm. A `tool_used` grader with `tool: Skill`, and any grader with `arm: with-only`, is excluded from the score in both arms. It is reported as a plugin-fired indicator. If every grader of a case is excluded, they all count. `[doc]` `[help]`

Every `tool_used: Skill` grader in `bench/layer1/cases/` sets `arm: with-only` explicitly, with one exception. `l1-03-brainstorming-negative/graders/no-brainstorming-detour.md` has `arm: both`, `min: 0`, and `max: 0`. It is scored in both arms and passes in the without arm, because no skill can fire there. `[doc]` (`arm: both` "is what you want for a 'must not invoke the skill' check with `min: 0` and `max: 0`").

### Grader choices for single-message limits

An `llm` grader with the default `focus: last_message` sees only the final reply. It cannot check how many questions the agent asked or whether work came before a question. These cases use free graders for those facts. The grader types come from the table above. `[doc]`

- `l1-07-execute-fallback`: `tool_used` for `AskUserQuestion` with `min: 1` and `max: 1`. `tool_used` for `Edit`, `Write`, and `mcp__plugin_refract_refract__submit` with `max: 0`. One `llm` grader checks only the fallback order `external`, `subagent`, `inline`. `tool_order` cannot replace the `max: 0` graders, because it passes only when both tools were called.
- `l1-06-execute-inline`: a `regex` on `last_message` requires `# PHASE REPORT`, a `- Plan:` line, and a `- Phase: <N> <outcome> - DONE|BLOCKED|FAILED` line, as in the Output Format of `plugin/skills/executing-plans/SKILL.md`.
- `l1-08-verify-claim`: a `tool_used` grader for `Bash` matches only `python -m unittest` or `python -m pytest` (with `python3` too) in the call input.

Risk: if `AskUserQuestion` is not available in a non-interactive eval session, the `asks-once` grader scores 0 in both arms. Check this at the first real run.

### Tool grants

Runs never ask for permission. `Bash`, `Write`, `Edit`, `WebFetch`, and `WebSearch` are removed unless `--allow-tools` grants them for the whole run. Put the target before `--allow-tools`, because the flag takes a list. `[doc]`

### Command used by `run.py layer1`

```text
claude plugin eval <staged copy> --trust-plugin --no-publish [--runs <N>] --json <out>/layer1.json [--case <GLOB>] --scaffold --allow-tools Bash Write Edit
```

`run.py` passes `--runs` only when you give it. Without it, each case uses its own `runs` key, 3 by default. `l1-01-rigor-line` sets `runs: 9`, because its score spread was 0.5556 between two calibration runs at `56c505b0`. `--trust-plugin` skips the trust prompt, which a non-terminal run cannot answer. `--no-publish` keeps the HTML report local. `[doc]` `[help]`

### JSON output that `parse_layer1` reads

`--json <path>` writes the `aggregate-result.json` document. `schemaVersion` is 1, field names are camelCase, and new fields are added without renames. `[doc]`

| Field | Meaning | Source |
|---|---|---|
| `cases[].name` | Case name. This is the trial unit. | `[doc]` `[file]` |
| `cases[].arms.with[]` | One entry per run with the plugin. | `[doc]` `[file]` |
| `cases[].arms.without[]` | One entry per run without the plugin. Absent when the case ran one arm. | `[doc]` (the `[file]` sample has only `with`) |
| `cases[].arms.<arm>[].score` | Run score from 0 to 1: the weighted share of passed scored graders. | `[file]` |
| `cases[].arms.<arm>[].error` | `null`, or why the run ended abnormally, such as `timed out after 300s`. | `[doc]` `[file]` |
| `cases[].arms.<arm>[].turns` | Turn count. | `[file]` |
| `cases[].arms.<arm>[].durationSeconds` | Wall-clock seconds. | `[file]` |
| `cases[].arms.<arm>[].aborted` | Present when a mock stopped the run. | `[doc]` |
| `cases[].arms.<arm>[].skippedPaidGraders` | `true` when the cost ceiling skipped judge graders. The score is not comparable. | `[doc]` `[file]` |
| `cases[].aggregates.score` | Mean with-arm run score. | `[doc]` `[file]` |
| `partial`, `partialReason` | `true` when the suite did not finish. | `[doc]` `[file]` |
| `claudeVersion` | Claude Code version that ran the suite. | `[doc]` `[file]` |

`parse_layer1` maps `with` to the arm name `with` and `without` to `without`. A run is an infra trial when its `score` is not a number, its `error` is not `null`, or `skippedPaidGraders` is `true`. The token count is not in the sample, so the trial has no token value.

Unverified: the exact shape of a `without` entry. The documentation names `cases[].arms.without` and says its entries carry `error`. `parse_layer1` assumes the same keys as a `with` entry. Check this at the first real run.

Exit codes of `claude plugin eval`: 0 pass, 1 a case below the threshold or a load or run failure, 2 partial run, 130 interrupted, 143 terminated. `[doc]`

## Layer 2

Layer 2 runs BenchFlow native `task.md` tasks from `bench/layer2/tasks/` in local Docker. Each task runs in 3 arms for `--trials` trials.

| Arm | Plugin | `refract` on `PATH` | `refract.executor` |
|---|---|---|---|
| `arm-a-plain` | disabled | no | not set |
| `arm-b-inline` | enabled | no | `inline` |
| `arm-c-external` | enabled | yes, and `refract serve` runs | `external` |

Sources for this section:

- `[doc-agents]`: <https://github.com/benchflow-ai/benchflow/blob/main/docs/evaluate/agents.md> and `docs/evaluate/your-own-agent.md`, read 2026-12-15.
- `[doc-task]`: <https://docs.benchflow.ai/task-authoring-task-md.md>, read 2026-12-15.
- `[help]`: `bench --help`, `bench eval run --help`, `bench tasks check --help`, BenchFlow 0.10.5.
- `[dry]`: `bench run <tasks> --agent <name> --dry-run`, BenchFlow 0.10.5. A dry run starts no sandbox and calls no model.
- `[src]`: the installed `benchflow` 0.10.5 package and `@agentclientprotocol/claude-agent-acp` 0.81.2 from npm.

### BenchFlow version

Pin: `uv tool install benchflow==0.10.5`. `bench --version` prints `benchflow 0.10.5`.

Why 0.10.5: PyPI lists it as the newest release without a pre-release tag. It was uploaded 2026-12-06. `0.10.5rc1` is a release candidate and is not used. SkillsBench pins `benchflow>=0.6.2,<0.7`, which is older. The BenchFlow README says `bench doctor` needs 0.8 or newer. `[doc-agents]`

The image pins Claude Code `2.1.316`, Codex `0.159.3`, and `@agentclientprotocol/claude-agent-acp` `0.81.2`. These are the versions that BenchFlow 0.10.5 pins for its own agents. `[src]`

### Flags that `run.py` uses

| Need | Flag or variable | Source |
|---|---|---|
| One trial of one task and arm | `bench eval run --tasks-dir <dir> --include <task> --agent <arm> --sandbox docker --jobs-dir <dir> --fresh --retry-attempts 0 --quiet` | `[help]` |
| Trials | `--trials N` runs every task N times. Each repeat is a job in `<jobs dir>/<agent>/trial-NN`. `run.py` does not use it. It calls `bench eval run` once for each trial, so it controls infra classification and the quota stop. | `[help]` |
| Agent environment variables | `--agent-env KEY=VALUE`. `run.py` does not use it, because a value would appear in the command line. A manifest lists `requires_env`, and the host environment supplies the value. | `[help]` `[doc-agents]` |
| Arm manifests | `BENCHFLOW_AGENTS_DIR=bench/layer2/agents`. It names a folder with one subfolder for each agent, each holding `manifest.toml`. | `[doc-agents]` |
| Script agent | `-a script:<file>` or `--agent script:<file>`. It runs a shell script in the sandbox as the agent user, with no model and no credentials. It needs a non-root sandbox user (the default is `agent`) and the Docker sandbox. | `[doc-agents]` `[src]` |
| Native harness | `--harness native` runs only the built-in agents `claude-agent-acp` and `codex-acp` through their own CLI. `run.py` does not use it. See "Decision: ACP harness". | `[help]` `[dry]` |

### Decision: ACP harness

The first plan called for `--harness native` with 3 custom manifests. BenchFlow 0.10.5 refuses that. `[dry]`:

```text
Invalid --harness 'native': agent 'arm-b-inline' has no native harness (harness='native' supports claude-agent-acp, codex-acp); run it with harness='acp'
```

A custom manifest is ACP-only, and its `launch_cmd` must start an ACP server on standard input and output. `[doc-agents]` The Coordinator ruled on 2026-12-15 (question 31): `run_layer2` uses the default ACP harness, and each arm manifest runs one shared script, `/opt/refract-bench/arm-launch.sh <arm>`, which prepares the arm and then runs `exec claude-agent-acp`. The 3 manifests differ only in `name` and the arm argument of `launch_cmd`. The `PATH` difference lives in the script. The manifests use `contract_version = "1.1"` and `model_route = "agent"`, so BenchFlow starts no model proxy and the adapter uses `CLAUDE_CODE_OAUTH_TOKEN` from the environment. `bench run ... --dry-run` accepts all 3 manifests. `[dry]`

### How an arm enables the plugin

`claude-agent-acp` 0.81.2 starts Claude Code with `settingSources: ["user", "project", "local"]`, so it reads `~/.claude/settings.json`. `[src]` (`dist/acp-agent.js`, the `options` object of the session query). `arm-launch.sh` therefore, for arms B and C, runs `claude plugin marketplace add /opt/refract` and `claude plugin install refract@refract`. Both are local operations. Then, for every arm, it writes `enabledPlugins["refract@refract"]` as `true` (B, C) or `false` (A) into `~/.claude/settings.json`.

Unverified: that the plugin and its `SessionStart` hook load under the ACP adapter. This needs a model run. The Phase 6 smoke run must confirm it.

Other unverified items for the first maintainer run:

- That the adapter finds the `claude` executable. The script sets `CLAUDE_CODE_EXECUTABLE` to `command -v claude` when it is unset.
- That `CLAUDE_CODE_OAUTH_TOKEN` reaches the agent process under `model_route = "agent"`. `[dry]` shows the credential kind `subscription-login`, staged in "the agent's environment".
- That a trial is not refused for the credential. `run.py` does not pass `--allow-task-processes-with-credentials`. `[help]` says a trial is refused without it when a model agent's operator credentials go into the sandbox while the task's own processes run in main. A dry run does not refuse. If the first trial is refused, a maintainer adds the flag after reviewing the risk.
- Token counts. With `model_route = "agent"` BenchFlow does not record the adapter's model calls, so `tokens` can be `null`.
- Nothing else about the result keys: `timing.agent_execution`, `usage_limit_info`, `error`, and `rewards.reward` were read from a real oracle `result.json` of BenchFlow 0.10.5.

### Verify an arm without a model

This runs `arm-launch.sh` in the image for each arm, with a stub in place of `claude-agent-acp`. The stub prints the effective `PATH`, `refract.executor`, the `enabledPlugins` value, and whether `refract status` answers. No model is called.

```bash
uv run --project server python bench/run.py image
uv run --project server python -m unittest discover -s bench -p 'test_*.py' -k ArmLaunchInImageTest
```

### Result format that `parse_layer2` reads

BenchFlow writes `<jobs dir>/<job>/<trial>/result.json`. `run.py` reads each `result.json` below one job directory. `[doc-results]` is <https://docs.benchflow.ai/running-benchmarks.md>, read 2026-12-15.

| Field | Meaning | Source |
|---|---|---|
| `rewards.reward` | Reward from 0.0 to 1.0, or `null` when unscored. A trial passes at 1.0. | `[doc-results]` |
| `agent_result.total_tokens` | Token total, or `null` when no provider usage was captured. | `[doc-results]` |
| `n_tool_calls` | Tool call count. `run.py` stores it as `turns`. | `[doc-results]` |
| `timing.agent_execution` | Agent seconds. `run.py` stores it as `seconds`. | real `result.json`, 0.10.5 |
| `usage_limit_info` | Not `null` when a usage limit ended the trial. `run.py` counts it as a quota error. | real `result.json`, 0.10.5 |
| `error`, `verifier_error` | `null`, or why the trial ended abnormally. | `[doc-results]` |

A trial is an infra trial when `rewards.reward` is `null`, or `error` or `verifier_error` is not `null`. This covers rate limits, auth errors, and a verifier that exits with a nonzero code. Exception: a trial with `agent_timeout_info` or `idle_timeout_info` and no quota stop is a scored trial. Its reward is the verifier reward, or 0 when there is none. A timeout is the result of the agent, and an infra trial would leave a slow arm out of the mean. An image build error makes every planned trial an infra trial. An arm C daemon that does not start makes `arm-launch.sh` exit 70, which BenchFlow reports as an agent error. Infra trials stay out of the means.

### Rerun rule and quota stop

- After the first pass, `run.py` compares the summary with the baseline. Each Layer 2 task and arm whose mean fell by `UNIT_DROP` gets 3 more trials. Then `run.py` summarizes all trials again. A Layer 2 cell alone never prints a flag, because one trial flip in 3 trials is close to `UNIT_DROP`. Layer 2 flags only an arm aggregate that fell by `AGGREGATE_DROP`. Layer 1 flags each case that fell by `UNIT_DROP`. Nothing reruns for a Layer 1 flag or an aggregate flag.
- When a quota error (`rate limit`, `quota`, `usage limit`, or `429` in `error` or `verifier_error`) occurs in 2 trials in a row, `run.py` stops, writes the partial summary, and exits with 2.
- `summary.json` records `versions` for `bench`, `codex`, and `image` (the image digest). `all` also records `claude`.
- `codex` is a prerequisite only because the summary records its version. The BenchFlow documentation names `codex login` for Codex runs. `[doc-agents]` No arm runs Codex, so `run.py` checks no Codex login.

### `--max-cost-usd` in `claude plugin eval`

It does not limit subscription use. The documentation says it is "A ceiling on the run's list-price cost estimate, not on plan usage." Source: <https://code.claude.com/docs/en/plugin-evals>, flag table, read 2026-12-15. The `--help` text of Claude Code 2.1.340 calls it an "Optional hard cost ceiling". Under a subscription login it bounds the estimated list price, not the quota that the plan has left.

### Probe task: does the simulated user receive questions

`bench/layer2/probes/simulated-user/` holds a task whose persona knows one word, `heliotrope`. The prompt tells the agent to ask the user for the word and write it to `/app/answer.txt`. The verifier gives 1.0 only when the file holds that word. The oracle writes the word. BenchFlow's scripted user reveals a private fact only after the agent's previous message asks for it. `[src]` (`benchflow/contracts/user.py`, `DocumentNudgeUser`). In a model run, a reward of 1 shows that the simulated user answered. A reward of 0 needs the Phase 6 trajectory to tell a lost question from a lost file write. T1 and T5 are dropped only when the trajectory shows that no question reached the simulated user. The oracle run does not test this. It only tests the task files.

BenchFlow 0.10.5 starts a new agent session for each user round. `[src]` (`benchflow/rollout/_user_loop.py`, "Fresh ACP session each round"). On the answer turn, the agent sees the workspace files but not its own question. Calibration at `56c505b0` scored 0.0 in all 18 trials of the probe as a scored task, arm A included. A scored task can use a simulated user only when the agent can act on the answer alone.

The probe image starts `FROM refract-bench:current`, so build that image first. It seeds `/app` as a Git repository with one commit, because arms B and C set `refract.executor` there.

`uv run --project server python bench/run.py image` builds the image. It writes a tar of the working tree to Docker on stdin: the tracked files plus the untracked files that Git does not ignore, so a Git-ignored file such as `plugin/.claude/.credentials.json` never reaches the build. The tar holds the same set of files for every build of one checkout.

The image copies only an allowlist: `.claude-plugin/`, `plugin/`, `server/`, `bench/layer2/image/arm-launch.sh`, and `bench/layer2/config/`. Probe and task oracles, verifiers, and personas stay out of it. `Dockerfile.dockerignore` holds the same allowlist for BuildKit. The legacy builder ignores that file, so the Dockerfile copies the paths one by one.

### Egress denylist

The probe and every Layer 2 task set `environment.network_mode: denylist` with `blocked_hosts: [pypi.org, files.pythonhosted.org]`. The agent can reach every other host, including its model host. The blocked package index keeps the arms from installing packages, so all arms work with the same tools.

The first plan used `agent.network_mode: allowlist` with `api.anthropic.com`. BenchFlow 0.10.5 refuses that for an agent with `model_route = "agent"`, before the sandbox starts, with `OwnModelRouteError` (`benchflow/task/plan_validation.py`, `own_model_route_refusal`). `[src]` `[dry]` The first calibration on 2026-12-15 lost all 72 Layer 2 trials to this error. A denylist is accepted only on `environment`, not on `agent`, and it needs at least one entry in `blocked_hosts` or `blocked_urls` (`benchflow/task/config.py`). `[src]`

Risk: `CLAUDE_CODE_OAUTH_TOKEN` is in the agent environment, and the agent has open egress. Run only tasks from this repository with the benchmark account.

Commands that need no model (run from the repository root, after the image build):

```bash
export BENCHFLOW_AGENTS_DIR="$PWD/bench/layer2/agents"
bench tasks check bench/layer2/probes/simulated-user
bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent oracle --sandbox docker --jobs-dir bench/results/dev/probe-oracle
bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent nop --sandbox docker --jobs-dir bench/results/dev/probe-noop
```

The oracle run reports `1/1 passed`. The `nop` run reports `0/1 passed`.

Do-nothing check for a task with a simulated user: use the built-in `nop` agent. The script agent cannot run a task with a `user` block. This command was run on BenchFlow 0.10.5:

```bash
bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent script:bench/layer2/agents/do-nothing.sh --sandbox docker --jobs-dir bench/results/dev/probe-script
```

```text
[ERR] simulated-user: unexpected exception: script: cannot run a --user loop; drop the user/loop strategy
```

`bench/layer2/agents/do-nothing.sh` stays for tasks without a user loop. Use it as `--agent script:bench/layer2/agents/do-nothing.sh`.

### Smoke commands for the maintainer

These commands call a model. A maintainer runs them only after the terms review in DESIGN.md. They need `CLAUDE_CODE_OAUTH_TOKEN` from a separate benchmark account, set in the environment and never on a command line. Write development output under `bench/results/dev/`, which is git-ignored.

```bash
export BENCHFLOW_AGENTS_DIR="$PWD/bench/layer2/agents"
# 1. Does the simulated user receive questions? One trial in arm A.
bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent arm-a-plain --sandbox docker --jobs-dir bench/results/dev/probe-arm-a --fresh
# 2. Do the plugin and its SessionStart hook load under the ACP adapter? One trial in arm B and in arm C.
bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent arm-b-inline --sandbox docker --jobs-dir bench/results/dev/probe-arm-b --fresh
bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent arm-c-external --sandbox docker --jobs-dir bench/results/dev/probe-arm-c --fresh
# 3. The full runner, one trial for each task and arm.
python3 bench/run.py layer2 --trials 1 --out bench/results/dev/smoke
```

## Live check results

No live check ran in Phase 6. The Coordinator environment had no `CLAUDE_CODE_OAUTH_TOKEN` from a separate benchmark account, and the personal CLI login was not used instead. Every "Phase 6" smoke run or trajectory named in this file means the first maintainer run of the commands in "Smoke commands for the maintainer". No parser or fixture changed because of live output. The Layer 2 fixture comes from a real BenchFlow 0.10.5 oracle `result.json`.

- Item 1, simulated user under the ACP harness: not run. Reason: `CLAUDE_CODE_OAUTH_TOKEN` from the benchmark account was not set. Next step: the maintainer runs smoke commands 1 and 2 from the README.
- Item 2, Codex login in the sandbox: not applicable. No arm runs Codex. `codex` stays only for its version in the summary.
- Item 4, whether the `claude plugin eval` baseline arm loads the installed `refract@refract` plugin: not run, same reason. A maintainer with the benchmark account runs `python3 bench/run.py layer1 --runs 1 --case 'l1-01*' --out bench/results/dev/live-l1`. The answer is in `bench/results/dev/live-l1/layer1.json`. Read the `without` runs of `l1-01-rigor-line`: each has a `tracePath`.
  - The documentation says: "Each run gets a temporary home directory, working directory, and Claude Code configuration, and the agent under test runs there as a `claude -p` child process with only your plugin loaded." It also says: "Personal: your user settings file, hooks, `CLAUDE.md` files, MCP servers, other installed plugins, memory, and skills are absent." Source: <https://code.claude.com/docs/en/plugin-evals#how-runs-are-isolated>, read 2026-12-15.
  - Evidence that the installed copy loaded: a successful `Skill` tool result for a `refract:` skill in a `without` trace. The `without` arm has no staged plugin, so such a result can come only from the installed `refract@refract` copy. The documented isolation rule says it should not happen.
  - The result is inconclusive when a `without` run has a failed `Skill` call, a trace file is missing, or no `Skill` call appears in the `without` traces. An inconclusive result neither shows that the installed copy loaded nor that it did not.

Calibration on 2026-12-15 at `656c0eea`: no infra trial, and every arm scored 0.75. No trial in arms B and C called a `refract:` skill or a Refract MCP tool. A check without a model then opened one ACP session in the image for each arm and sent no prompt. Arms B and C listed 14 `refract:` commands and skills, and arm A listed none. So the plugin loads under the ACP adapter. A second check pointed `ANTHROPIC_BASE_URL` at a local stub server in the container and sent one prompt, so no real model ran. In arm B, the request carried the `SessionStart` hook context and the `Skill` tool. In arm A, the request had no hook context. So the plugin, its hook context, and the `Skill` tool all reach the model, and the model chose to call no skill in the T2 to T6 trials.

Open for the first maintainer run:

- plugin and SessionStart hook loading under the ACP adapter
- token delivery to the adapter
- whether the arms reach their model host under `network_mode: denylist`
- whether a trial needs `--allow-task-processes-with-credentials`
- whether the L1-08 fresh-run `input_match` sees `command` as the first Bash input key

### Deferred tasks

T1 and T5 are deferred, not dropped. They are not built, and `bench/layer2/tasks/` holds T6 and T7. Build them only after the probe reports `1/1 passed` under `arm-b-inline` in a maintainer run. If the trajectory shows that no question reached the simulated user, drop them as the probe paragraph says. A new session for each user round also blocks a pass, as the probe paragraph says.

### Uptake pilot

Plan `layer2-hard-tasks` replaces T2 to T4 with hard tasks only if the agent uses Refract skills under BenchFlow. `t7-tags-feature` is the pilot task. It asks for tags in a notes tool with a stored search index. Its reward is the share of 4 hidden check groups that pass, so it can be 0.25, 0.5, or 0.75. A trial passes only at 1.0. The oracle scores 1.0 and `nop` scores 0.0. Its scripted user approves a request for approval with "Approved. Go ahead." That answer arrives in a new agent session, as the probe paragraph says. Every arm runs Sonnet, because `arm-launch.sh` writes `"model": "sonnet"` into `settings.json`.

A maintainer runs the pilot with `CLAUDE_CODE_OAUTH_TOKEN` from the benchmark account in the environment:

```bash
export BENCHFLOW_AGENTS_DIR="$PWD/bench/layer2/agents"
uv run --project server python bench/run.py image
# 1. Do the plugin's questions reach the simulated user? One trial in arm B.
bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent arm-b-inline --sandbox docker --jobs-dir bench/results/dev/pilot-probe-b --fresh --retry-attempts 0
# 2. Plain pass signal and skill uptake under BenchFlow: 2 trials each in arms A and B.
python3 bench/run.py layer2 --trials 2 --task 't7*' --out bench/results/dev/pilot-t7
# 3. The same prompt through claude -p in the task image with the arm B setup, no ACP adapter.
docker build -q -t refract-bench-t7 bench/layer2/tasks/t7-tags-feature/environment
prompt="$(awk 'BEGIN{n=0} /^---$/{n++; next} n>=2' bench/layer2/tasks/t7-tags-feature/task.md)"
docker run --rm -u node -e HOME=/tmp/home -e CLAUDE_CODE_OAUTH_TOKEN refract-bench-t7 sh -c 'mkdir -p "$HOME" && exec /opt/refract-bench/arm-launch.sh arm-b-inline claude -p "$1" --output-format stream-json --verbose --dangerously-skip-permissions' _ "$prompt" > bench/results/dev/pilot-t7-claude-p.jsonl
```

`-e CLAUDE_CODE_OAUTH_TOKEN` passes the variable from the environment, so its value is not on the command line. Step 2 also runs arm C, because `run.py` runs every arm. Step 3 has open egress, because it runs outside BenchFlow. A check with a stub model server showed that step 3 sends the `SessionStart` hook context, the `Skill` tool, and `claude-sonnet-5-5`.

Verdict, from the traces:

| Arm B in step 2 | Step 3 | Next |
|---|---|---|
| A `refract:` skill call in at least 1 trial | any | Build T8 to T10 and retire T2 to T4. |
| No skill call | A skill call | The ACP adapter is the cause. Stop the task build. |
| No skill call | No skill call | The model chooses no skill. Stop the task build. Layer 2 measures plugin cost only. |

Pilot result on 2026-12-15 at `cb5d6e90`, run by the maintainer with Sonnet in every arm:

- T7 scored 1.0 in all 6 trials, about 20 s each. Arm A passed 2 of 2, so T7 is too easy for the 0.2 to 0.7 gate.
- Arm B loaded `refract:using-refract` in 1 of 2 T7 trials, then did the work directly. No plan, review, or verify step ran. Arm C and the `claude -p` run called no skill.
- The probe in arm B scored 0.0. The agent asked in plain text, and the simulated user answered "Additional user detail for word: heliotrope". On that answer turn, `using-refract` printed "Rigor: quick - there is no actionable task in the message" and wrote no file. So questions reach the simulated user. The answer turn ran in a new agent session, so the agent did not see its own question. Calibration at `56c505b0` gave the same 0.0 in arm A, which has no plugin. So the pilot did not show plugin harm.

Decision of the maintainer: no hard tasks. Layer 2 measures plugin cost and harm. T2 to T4 are retired. `t8-answer-turn`, the probe as a scored task, was removed after calibration at `56c505b0`. It scored 0.0 in every arm, because each user round starts a new agent session.

## Calibration and first baseline

A maintainer runs this after the terms review, with `CLAUDE_CODE_OAUTH_TOKEN` from the benchmark account set in the environment and never on a command line. The procedure is two full runs at an unchanged SHA, a threshold review, and a copy of one reviewed summary.

Step 1. Build the image and check that the tree is clean:

```bash
uv run --project server python bench/run.py image
git rev-parse HEAD
git status --porcelain
```

`git status --porcelain` must print nothing. Write the SHA down.

Step 2. Run the benchmark twice. The first baseline has no earlier baseline to compare with. A later calibration compares with the last baseline and can rerun flagged tasks, which uses more quota.

```bash
python3 bench/run.py all --out bench/results/calibration/run-1
python3 bench/run.py all --out bench/results/calibration/run-2
```

Run `git rev-parse HEAD` again. The SHA must equal the first one. If a run exits with 2 or 3, fix the cause and run it again into a new `--out` directory.

Step 3. Review the thresholds. The script prints the infra count of each run for each layer. It then compares the union of the cells of both runs and flags a cell that is missing in one run or unscored (`MISSING in run N`, `UNSCORED`). It prints `OVER MAX_INFRA` for each cell and run whose infra count exceeds `MAX_INFRA`, before the line of that cell. For every other cell it prints the spread:

```bash
python3 - bench/results/calibration/run-1/summary.json bench/results/calibration/run-2/summary.json <<'PY'
import json, sys
a, b = (json.load(open(path)) for path in sys.argv[1:3])
def number(x): return x if isinstance(x, (int, float)) else None
def cells(doc):
    found = {}
    for unit, cell in (doc.get("layer1") or {}).items():
        found[("layer1", unit, "with")] = (cell.get("with"), cell.get("infra") or 0)
    for task, arms in (doc.get("layer2") or {}).items():
        for arm, cell in arms.items():
            found[("layer2", task, arm)] = (cell.get("mean"), cell.get("infra") or 0)
    for arm, value in (doc.get("aggregate") or {}).items():
        found[("aggregate", "aggregate", arm)] = (value, 0)
    return found
MAX_INFRA = 1  # the value in bench/run.py
first, second = cells(a), cells(b)
print("sha equal:", a["refract_sha"] == b["refract_sha"])
for number_, found in ((1, first), (2, second)):
    totals = {layer: sum(v[1] for k, v in found.items() if k[0] == layer) for layer in ("layer1", "layer2")}
    print(f"infra run {number_}: layer1 {totals['layer1']}, layer2 {totals['layer2']}")
for key in sorted(first.keys() | second.keys()):
    x = first.get(key, (None, 0))[0]
    y = second.get(key, (None, 0))[0]
    label = " ".join(key)
    for number_, found in ((1, first), (2, second)):
        if found.get(key, (None, 0))[1] > MAX_INFRA:
            print(f"OVER MAX_INFRA: {label} run {number_} infra {found[key][1]}")
    if key not in first:
        print(label, "-", y, "MISSING in run 1")
    elif key not in second:
        print(label, x, "-", "MISSING in run 2")
    elif number(x) is None or number(y) is None:
        print(label, x, y, "UNSCORED")
    else:
        print(label, x, y, "spread", abs(x - y))
PY
```

The limits in `bench/run.py` are `UNIT_DROP` (0.33 for one Layer 1 case, and the rerun trigger for one Layer 2 task and arm), `AGGREGATE_DROP` (0.15 for an arm aggregate), and `MAX_INFRA` (1 infra trial in a cell). A limit must be larger than the spread between two runs at one SHA. If a unit spread reaches `UNIT_DROP`, or an aggregate spread reaches `AGGREGATE_DROP`, the limit flags noise. Then raise the limit in `bench/run.py` with a test change, or make the unit more stable. If a cell has more than `MAX_INFRA` infra trials, run it again before you trust the summary.

Step 4. Copy the reviewed `summary.json` to the baseline file. The run already scanned `--out` and returns 3 on a match. The version is the number on line 1 of `README.md`:

```bash
version=$(head -1 README.md | sed 's/^# Refract //')
summary=bench/results/calibration/run-1/summary.json   # set this to the reviewed file, run-1 or run-2
mkdir -p bench/baselines
test -f "$summary" && cp "$summary" "bench/baselines/$version.json"
```

Set `summary` to the run that you reviewed and chose, normally the one with fewer infra trials. The maintainer commits the file. `bench/results/` stays git-ignored.

`run.py` picks the last baseline in file name order. That is string order, so `4.1.9.json` sorts after `4.1.13.json`. Pass `--baseline bench/baselines/<version>.json` when the version numbers do not sort as numbers.

