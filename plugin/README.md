# Refract

A Claude Code plugin that runs coding work through three gates:
**Plan → Execute → Review**. Claude acts as Coordinator: it brainstorms and
plans with you, delegates implementation and independent review to the
selected Executor, and owns every checkpoint, the optional end commit, and
every verification. Git is optional.

## Prerequisite: Refract

Execute and Review require a running Refract server under both Executors,
because the plan board and the checkpoints live there. The `.mcp.json` entry
uses the default endpoint documented in the
[tool contract](skills/coordinating-work/references/tool-contract.md).
For another host or port, set `refract_url` in `/plugin configure refract@refract`.
For MCP authentication, set `refract_token` in the same dialog. Restart Claude Code
to apply changes. Claude Code stores sensitive options in its credential store.

Every session starts as Coordinator. At session start, resume, clear, and
compact, the SessionStart hook starts `refract serve` in the background when the
daemon is down and `refract` is on PATH. It adds a short context with the
direct-work rule, and it gives the update notice. A worker job session gets
nothing from the hook.

Without Refract, brainstorming and plan authoring still work; consultation is
skipped and recorded, and execution offers the other Executor.

In interactive Claude Code sessions, the `refract-jobs` monitor runs
`refract watch` and notifies Claude when a current-project job ends or asks a
question. Claude can call `wait` to read the details. The monitor exits quietly
if `refract` is missing. Plugin monitors do not run with `-p`. The monitor uses
the daemon information in `REFRACT_HOME`, not the plugin MCP configuration.

## Session replies through a channel

The default `relay_mode` is `hooks`. To use the research preview channel, set
`relay_mode` to `channel` in `/plugin configure refract@refract`, then restart
Claude Code with:

```bash
claude --dangerously-load-development-channels plugin:refract@refract
```

The Stop hook posts the assistant message without waiting. Dashboard replies and
replies from the configured Telegram user arrive as channel events. Claude can
send a message through the channel `reply` tool. The channel uses
`CLAUDE_CODE_SESSION_ID` and has no session ID fallback. If it is missing or
empty, the channel stays idle. If `/clear` changes the session ID, restart Claude
Code with the same command to bind the channel to the new session. Events are
not delivered when the channel is not loaded.

In channel mode, tool permission requests also appear on the dashboard and in
Telegram. Choose Allow or Deny. The local terminal prompt remains available.
Permission previews can contain commands, paths, file contents, or secrets.

## Install

After the marketplace is published, install the plugin with:

```bash
claude plugin marketplace add sitien173/refract
claude plugin install refract@refract
```

### Run without Refract

Set `REFRACT_DISABLE=1` for Claude Code; `true` and `yes` also work. The
SessionStart hook then starts no daemon, makes no update check, and tells the
agent to ignore Refract. The session relay hooks and the `refract-jobs` monitor
also turn off. The skills and MCP server stay installed:

```bash
REFRACT_DISABLE=1 claude -p "Summarize this repository"
```

To unload the plugin itself for one Claude Code run, override
`enabledPlugins` with the plugin ID from `/plugin`:

```bash
claude -p --settings '{"enabledPlugins":{"refract@refract":false}}' "Summarize this repository"
```

## Installing

`refract install -p claude` installs the plugin through the Claude Code CLI. `refract uninstall -p claude` removes it. `-p` accepts `claude` or `all`.

```bash
refract install -p claude
refract install -p all --dry-run
refract uninstall -p claude
```

Claude Code supports `--scope user`, `project`, and `local`. The default is `user`. `--dry-run` prints the planned commands without changing state. It still runs read-only plugin and marketplace checks. Each command reports its result. A failed step prints applied commands and an undo command where available. Refract does not roll back automatically.

### Marketplace removal

`refract install` skips the marketplace step when a `refract` marketplace already points at the same source. A `refract` marketplace with a different source is a failure, and Refract does not overwrite it.

`refract uninstall` removes the plugin first. It removes the `refract` marketplace only when its source is Refract and no other plugin from that marketplace is still installed. When it keeps an existing `refract` marketplace, it prints `<host>: note: marketplace refract kept: <reason>`. When the plugin is not installed, uninstall leaves the marketplace alone.

### Source

`--source` defaults to `https://github.com/sitien173/refract`. Claude Code receives it as `sitien173/refract`. A value that contains `://` or starts with `git@` is used as given. Any other value is a local path, expanded and made absolute.

`--source owner/repo` is therefore a local path, not a GitHub repository. To install a fork, pass the full URL.

A fork URL installs through `refract install --source <url>`. Update forks manually with the Claude Code CLI.

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Claude Code succeeded or was already in the requested state. |
| `1` | Claude Code failed or was not found, another install holds the lock, or the lock file cannot be opened. |
| `2` | Usage error or unsupported scope. |

## Updating

`refract update` checks GitHub for the latest release, writes `${REFRACT_HOME:-~/.refract}/update-check.json`, and prints the status line plus the upgrade command for Claude Code. When a newer release exists, it downloads the binary for the platform, checks its SHA-256, and replaces itself. It does not stop the daemon or modify host plugin state. Run `refract restart` to run the new version. To move from the Python server, see [Move from the Python server](../server/README.md#move-from-the-python-server).

`refract update --check` runs at most once per 24 hours, skips if another check holds the lock, writes the result to `${REFRACT_HOME:-~/.refract}/update-check.json`, and prints nothing.

The SessionStart hook reads the cached check result and tells you and the model when an update is available. It makes no network call. When the cache is missing or older than 24 hours, it starts a detached `refract update --check` in the background.

While `refract serve` runs, the daemon checks for a newer stable release 15 seconds after start and every hour after that, throttled to at most one automatic release check per 24 hours, shared through `${REFRACT_HOME:-~/.refract}/update-check.json` across the daemon, the SessionStart hook, and `refract update --check`. When a newer stable release is cached, the dashboard shows a closable update banner with `Refract <version> is available. Run: refract update`. When `[notifications].enabled = true`, the daemon attempts one desktop notification for each newer version it detects: it records the claimed version in `${REFRACT_HOME:-~/.refract}/update-notified.json` before attempting delivery and does not retry a failed delivery.

Set `REFRACT_NO_UPDATE_CHECK` to `1`, `true`, or `yes` in any letter case to turn off the SessionStart notice and background check, the daemon hourly check, `refract update --check`, the dashboard banner, and the update desktop notification.

## Executors and the gate

The Executor decides who runs implement, review, and advise work. After
`writing-plans` writes a plan, it lists the Executor values and asks
for the Executor (`hybrid` by default, or `external`), the review strategy (`phase` by default, `big`, `plan`,
or `off`), the worker session, and the next step. The plan board keeps the
answers. Pass `--executor hybrid` or `--executor external` to the execute commands to change the
Executor later. A board without an `executor` key uses `hybrid`.

The worker session is `long-lived` by default: one worker session for each agent
across the phases of a plan. A new one starts only after a context overflow, a
dead session, or in a multi-phase wave. Choose `auto` to let the Coordinator
decide at each job. It passes `fresh=true`, or launches a new host agent, and
records the reason. Under `external`, the server keys the phase jobs of the plan
to `<slug>:phase:*`. Phases that run at the same time, in a multi-phase wave,
keep their own sessions.

| Executor | Implement | First reviewer | Fallback reviewer | Advise |
| --- | --- | --- | --- | --- |
| `hybrid` (default) | Host agent: a `refract:worker` teammate with Agent Teams, else a sub-agent | `/code-review` in a host job | External `review` job | External Refract job |
| `external` | External Refract job | External `review` job | `/code-review` in a host job | External Refract job |

Under `hybrid`, `/code-review` uses a Claude model, also when a Claude model wrote the code. Under `external`,
the review job can use another vendor.

With no host agent tool, `hybrid` becomes `external`. With no external worker,
`external` becomes `hybrid`. With no reviewer at all, Quality is `PASS_WITH_DEBT`
with the debt "Quality not reviewed".

The review strategy sets which phases get a quality review:

| Strategy | Quality review |
| --- | --- |
| `phase` (default) | Each phase |
| `big` | Phases that `PLAN.md` marks `**Scope:** big` |
| `plan` | The whole plan, once, at the last open phase |
| `off` | None. Quality is `PASS_WITH_DEBT`. |

The specification check and the worker checks run for each phase under every strategy.
An old board with `quality_review` `on` reads as `phase`.

A host job gives a host agent the same board access as an external worker. The
Coordinator writes the line `[refract-job plan=<slug> phase=<N> role=worker|review]`
in the launch prompt or in the `SendMessage` text. A plugin hook opens the job,
replaces that line with `Refract job ID: <id>`, and closes the job when the reply
of the host agent holds an ERP or review block. A `/code-review` call with the same line, with `role=review`,
also opens a host job, and any final reply of that review closes it. The host agent runs `refract board prompt --job <id>`,
`refract board context --job <id>`, and `refract board post --job <id>`, asks with
`refract ask --job <id>`, and reports steps with `refract update-steps --job <id>`.
The Coordinator posts no copy of its notes or reply: the server writes the reply as
the `result` post. The job token stays in a file under `<REFRACT_HOME>/host-tokens/`
and never appears in a prompt or a post. A host job becomes `interrupted`
`[daemon] host_job_lease_s` (default 3600 s) after the last `refract` call or the
last change of a sub-agent transcript of the session. `cancel` closes a host job;
then stop the agent in the host.

Before the Coordinator answers a question with a path that the phase does not
claim, it adds the path to `PLAN.md` and the claims, and posts a `decision`.

Work is either direct or full gate. Direct work has no board and no checkpoint.
It applies only when you ask for it, or when the task stays in one component,
needs no design decision, and has no security, data-loss, migration,
concurrency, or public-interface risk. All other work runs the full gate: Plan,
Execute, the specification check, and the quality review that the strategy sets. After
`writing-plans`, you choose the review strategy.

The rules live in `skills/coordinating-work/references/executors.md`,
`skills/coordinating-work/references/review.md`, and
`skills/coordinating-work/references/review-strategies.md`.

The Coordinator sends the read-only `refract:scout` sub-agent, which runs on
Haiku, to gather context and to summarize long results, patches, logs, and
reports. This keeps the main context small. The Coordinator keeps the gate
decisions, the verification evidence, and every board, checkpoint, and job call.

## Plan board

Posts have 9 kinds: `prompt`, `note`, `journal`, `review`, `message`, `decision`,
`result`, `question`, and `answer`. Workers post only `note` and `message`. The
server writes `result` (one for each succeeded job), `question`, and `answer`. The
plugin writes no new `journal` posts. `board_read` returns post headers, the debt
rows, and, with `view="journal"` and a phase, the phase journal. Debt and completed
phases are rows: `board_write` has `debt_add` and `debt_remove`, and `op=phase`
sets `summary`, `spec_status`, and `quality_status`. Workers read the board only with
`refract board prompt` and `refract board context`.

Review patches leave out the text of generated files that match
`[checkpoint] patch_exclude`. The user sets it by hand in
`<repo>/.refract/config.toml`; see `skills/coordinating-work/references/checkpoints.md`.

## Commands

Each workflow skill is also a slash command. Claude also loads these skills when a request matches them.

| Command | Purpose |
| --- | --- |
| `/refract:brainstorming <idea>` | Clarify intent and trade-offs; ask before any adviser runs; write `DESIGN.md`. |
| `/refract:writing-plans <design>` | Turn a confirmed design into a phase plan. |
| `/refract:executing-plans [target] [--executor <value>]` | Run or resume one wave of phases through all three gates. |
| `/refract:executing-plans-autonomously [target] [--executor <value>]` | Autonomously execute all waves through final audit and consolidation. |
| `/refract:reporting-issues [problem or idea]` | Draft a Refract issue and post it after your approval. |
| `/refract:remember [text]` | Keep a preference or decision for later sessions, with `refract memory`. |

## Reporting issues

When the Coordinator notices a problem in Refract itself, it notes it and, at a
natural stop, offers an issue draft for `sitien173/refract`. It proposes at most
3 drafts per session, checks the draft for private data, and posts only after
you approve the exact text. Posting uses `gh` when it is logged in, otherwise a
prefilled link that you submit. Turn proposals off with
`git config --global refract.issues off`. `/refract:reporting-issues` still works.

## Parallel phases

- A phase may declare `**Depends on:** Phase 1, Phase 3` or `**Depends on:** none`. Without the line, it depends on the previous phase.
- A wave is every phase whose dependencies have their `accepted` checkpoint. A single-phase wave runs exactly as a sequential phase.
- A multi-phase wave sets file claims for every phase, runs the implement jobs at the same time in one project directory, validates once after every job ends, and reviews the phases in plan order as the review strategy sets.
- The Coordinator waits round-robin while several jobs are active. With more than four active jobs, a worker question can expire before it is answered.
- Wave mechanics live in `skills/coordinating-work/references/waves.md`.

## Skills

- `using-refract`: entry skill, also run as `/refract:using-refract`. Holds the routing rules and the direct-work rule.
- `coordinating-work`: Executor and the gate, Refract lifecycle, checkpoints, review, and the plan board.
- `brainstorming`, `writing-plans`, `executing-plans`, `executing-plans-autonomously`: the three gates and full-plan autonomous execution.
- `verifying-before-completion`: process discipline.
- `reporting-issues`: drafts Refract issues and posts them after your approval.
- `remember`: records the preferences and decisions that you state or select in user memory.

## Layout

```text
agents/     worker and read-only scout sub-agents
skills/     user-invocable commands, SKILL.md files, and references
shared/     worker contract, response protocol, note post template
hooks/      SessionStart hook, host job hook, session relay hooks, and the Refract pane mod in hooks/pane/
tests/      contract tests (`tests/run.sh`)
```

## Development

```bash
tests/run.sh
```

Runs the contract tests, then `claude plugin validate --strict` and the pane tests through `claude plugin test` when the CLI is available. CI requires the CLI. Versions are bumped by
`scripts/bump_version.py`, which updates every file that holds one; the tests
assert they match.

## License

MIT
