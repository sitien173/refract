# Refract

A Claude Code plugin that runs coding work through three gates:
**Plan → Execute → Review**. Claude acts as Coordinator: it brainstorms and
plans with you, delegates implementation and independent review to the
selected Executor, and owns every Git commit, anchor, and verification.

## Prerequisite: Refract

Execute and Review under the `external` and `hybrid` Executors require a
running Refract server. The `.mcp.json` entry
uses the default endpoint documented in the
[tool contract](skills/coordinating-work/references/tool-contract.md).
For another host or port, set `refract_url` in `/plugin configure refract@refract`.
For MCP authentication, set `refract_token` in the same dialog. Restart Claude Code
to apply changes. Claude Code stores sensitive options in its credential store.

At session start the plugin runs `refract status` and starts a detached
`refract serve` when the daemon is not running and `refract` is on PATH.

Without Refract, brainstorming and plan authoring still work; consultation is
skipped and recorded, and execution offers the next Executor.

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
SessionStart hook then skips the daemon check and replaces the coordinator
context with a notice to ignore Refract skills, commands, and MCP tools unless
the user asks for them. The skills and MCP server stay installed, so this
relies on the agent following the notice:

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

`refract update` checks GitHub for the latest release, writes `${REFRACT_HOME:-~/.refract}/update-check.json`, and prints the status line plus the upgrade commands for the server and Claude Code. It does not apply updates, stop the daemon, or modify host plugin state.

`refract update --check` runs at most once per 24 hours, skips if another check holds the lock, writes the result to `${REFRACT_HOME:-~/.refract}/update-check.json`, and prints nothing.

The SessionStart hook reads the cached check result and tells you and the model when an update is available. It makes no network call. When the cache is missing or older than 24 hours, it starts a detached `refract update --check` in the background.

While `refract serve` runs, the daemon checks for a newer stable release 15 seconds after start and every hour after that, throttled to at most one automatic release check per 24 hours, shared through `${REFRACT_HOME:-~/.refract}/update-check.json` across the daemon, the SessionStart hook, and `refract update --check`. When a newer stable release is cached, the dashboard shows a closable update banner with `Refract <version> is available. Run: refract update`. When `[notifications].enabled = true`, the daemon attempts one desktop notification for each newer version it detects: it records the claimed version in `${REFRACT_HOME:-~/.refract}/update-notified.json` before attempting delivery and does not retry a failed delivery.

Set `REFRACT_NO_UPDATE_CHECK` to `1`, `true`, or `yes` in any letter case to turn off the SessionStart notice and background check, the daemon hourly check, the dashboard banner, and the update desktop notification.

## Executors and Rigor

The Executor decides who runs implement, review, and advise work. Set a
repository default with `git config --local refract.executor <value>`, or pass
`--executor <value>` to the execute commands. Without either, the Executor is
`external`.

| Executor | Implement | Review |
| --- | --- | --- |
| `external` | Refract external agent | Refract external agent |
| `subagent` | `refract:implementer` | Read-only `refract:reviewer` |
| `inline` | Coordinator session | Coordinator session, recorded as debt |
| `hybrid` | `refract:implementer`, or the Coordinator | Refract external agent |

When the Executor is unavailable, the Coordinator proposes the next one in the
order `external`, `subagent`, `inline`.

Rigor decides which gates run. `using-refract` selects it from the risk of the
request, and you can name another value.

| Rigor | Plan files | Spec check and verification | Quality review |
| --- | --- | --- | --- |
| `quick` | No | Verification only | No |
| `reviewed` | No | Yes | Yes |
| `planned` | Yes | Yes | No |
| `full` | Yes | Yes | Yes |

The rules live in `skills/coordinating-work/references/executors.md` and
`skills/coordinating-work/references/rigor.md`.

## Commands

Each workflow skill is also a slash command. Claude also loads these skills when a request matches them.

| Command | Purpose |
| --- | --- |
| `/refract:brainstorming <idea>` | Clarify intent and trade-offs; write `DESIGN.md`. |
| `/refract:writing-plans <design>` | Turn a confirmed design into a phase plan. |
| `/refract:executing-plans [target] [--executor <value>]` | Run or resume one wave of phases through all three gates. |
| `/refract:executing-plans-autonomously [target] [--executor <value>]` | Autonomously execute all waves through final audit and consolidation. |
| `/refract:reporting-issues [problem or idea]` | Draft a Refract issue and post it after your approval. |

## Reporting issues

When the Coordinator notices a problem in Refract itself, it notes it and, at a
natural stop, offers an issue draft for `sitien173/refract`. It proposes at most
3 drafts per session, checks the draft for private data, and posts only after
you approve the exact text. Posting uses `gh` when it is logged in, otherwise a
prefilled link that you submit. Turn proposals off with
`git config --global refract.issues off`. `/refract:reporting-issues` still works.

## Parallel phases

- A phase may declare `**Depends on:** Phase 1, Phase 3` or `**Depends on:** none`. Without the line, it depends on the previous phase.
- A wave is every phase whose dependencies have landed. A single-phase wave runs exactly as a sequential phase.
- A multi-phase wave implements each phase in its own worktree, then integrates and reviews each phase on the main checkout in plan order.
- The Coordinator waits round-robin while several jobs are active. With more than four active jobs, a worker question can expire before it is answered.
- Wave mechanics live in `skills/coordinating-work/references/waves.md`.

## Skills

- `using-refract`: entry point; selects the Rigor.
- `coordinating-work`: Executor and Rigor, Refract lifecycle, Git ownership, review, handover.
- `brainstorming`, `writing-plans`, `executing-plans`, `executing-plans-autonomously`: the three gates and full-plan autonomous execution.
- `verifying-before-completion`: process discipline.
- `reporting-issues`: drafts Refract issues and posts them after your approval.

## Layout

```text
agents/     implementer and read-only reviewer sub-agents
skills/     user-invocable commands, SKILL.md files, and references
shared/     worker contract, response protocol, phase templates
hooks/      SessionStart hook that loads the coordinator context
tests/      contract tests (`tests/run.sh`)
```

## Development

```bash
tests/run.sh
```

Runs the hook and contract tests, then `claude plugin validate --strict` when the CLI is available. CI requires the CLI. Versions are bumped by
`scripts/bump_version.py`, which updates every file that holds one; the tests
assert they match.

## License

MIT
