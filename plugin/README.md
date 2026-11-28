# Refract

A Claude Code plugin that runs coding work through three gates:
**Plan → Execute → Review**. Claude acts as Coordinator: it brainstorms and
plans with you, delegates implementation and independent review to external
workers through Refract, and owns every Git commit, anchor, and verification.

## Prerequisite: Refract

Execute and Review require a running Refract server. The `.mcp.json` entry
uses the default endpoint documented in the
[tool contract](../server/src/refract/skills/coordinating-multi-model-work/references/tool-contract.md).
For another host or port, export `REFRACT_URL` before starting Claude Code:

```bash
export REFRACT_URL=http://127.0.0.1:9000/mcp
```

At session start the plugin runs `refract status` and starts a detached
`refract serve` when the daemon is not running and `refract` is on PATH.

Without Refract, brainstorming and plan authoring still work; consultation is
skipped and recorded, and execution stops at the setup check.

## Install

After the marketplace is published, install the plugin with:

```bash
claude plugin marketplace add sitien173/refract
claude plugin install refract@refract
```

This plugin supports Claude Code only. The daemon serves the Refract skills over MCP. See [Enable MCP skills](../README.md#enable-mcp-skills). Refract 3.0.10 is the last release that supports Codex, the Antigravity CLI and IDE, and Pi.

### Run without Refract

Set `REFRACT_DISABLE=1`; `true` and `yes` also work. The SessionStart hook
then skips the daemon check and replaces the coordinator context with a notice
to ignore Refract skills and MCP tools unless the user asks for them. The
skills and MCP server stay installed, so this relies on the agent following
the notice:

```bash
REFRACT_DISABLE=1 claude -p "Summarize this repository"
```

To unload the plugin itself for one Claude Code run, override
`enabledPlugins` with the plugin ID from `/plugin`:

```bash
claude -p --settings '{"enabledPlugins":{"refract@refract":false}}' "Summarize this repository"
```

## Installing

`refract install -p claude` installs the plugin by running the Claude Code CLI. `refract uninstall -p claude` removes it. `-p` takes only `claude`. Any other host name exits 2 and names Refract 3.0.10.

```bash
refract install -p claude
refract install -p claude --dry-run
refract uninstall -p claude
```

Claude adds the `refract` marketplace, then installs `refract@refract`. The result line is `installed`, `already installed`, `removed`, `not installed`, `skipped (dry run)`, or `failed: <reason>`. A failed step prints the commands already applied and an undo command where one exists. Nothing is rolled back automatically.

### Scopes

| Host | `--scope` values |
| --- | --- |
| `claude` | `user`, `project`, `local` |

The default is `user`. An unsupported scope exits 2 before any host command runs. A scope other than `user` acts on the current directory, which the command prints.

### Dry run

`--dry-run` prints each planned command as `claude: would run: <command>`. It runs no command that changes state. It still runs the read-only checks: `plugin list --json` and `plugin marketplace list --json`.

### Marketplace removal

`refract install` skips the marketplace step when a `refract` marketplace already points at the same source. A `refract` marketplace with a different source is a failure, and Refract does not overwrite it.

`refract uninstall` removes the plugin first. It removes the `refract` marketplace only when its source is Refract and no other plugin from that marketplace is still installed. When it keeps an existing `refract` marketplace, it prints `<host>: note: marketplace refract kept: <reason>`. When the plugin is not installed, uninstall leaves the marketplace alone.

### Source

`--source` defaults to `https://github.com/sitien173/refract`. Claude receives it as `sitien173/refract`. A value that contains `://` or starts with `git@` is used as given. Any other value is a local path, expanded and made absolute.

`--source owner/repo` is therefore a local path, not a GitHub repository. To install a fork, pass the full URL.

A fork URL installs through `refract install --source <url>`. Update forks manually with your host CLI.

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Claude Code succeeded or the plugin was already in the requested state. |
| `1` | The install failed, `claude` is not on PATH, another install holds the lock, or the lock file cannot be opened. |
| `2` | Usage error, unsupported scope, or a host other than `claude`. |

## Updating

`refract update` checks GitHub for the latest release, writes `${REFRACT_HOME:-~/.refract}/update-check.json`, and prints the status line plus the upgrade commands for the server and the `claude` host. It does not apply updates, stop the daemon, or modify host plugin state. After an upgrade, run `refract restart`, so the daemon serves the new skill text.

`refract update --check` runs at most once per 24 hours, skips if another check holds the lock, writes the result to `${REFRACT_HOME:-~/.refract}/update-check.json`, and prints nothing.

The SessionStart hook reads the cached check result and tells you and the model when an update is available. It makes no network call. When the cache is missing or older than 24 hours, it starts a detached `refract update --check` in the background. Set `REFRACT_NO_UPDATE_CHECK=1` to turn off the notice and the background check.

## Parallel phases

- A phase may declare `**Depends on:** Phase 1, Phase 3` or `**Depends on:** none`. Without the line, it depends on the previous phase.
- A wave is every phase whose dependencies have landed. A single-phase wave runs exactly as a sequential phase.
- A multi-phase wave implements each phase in its own worktree, then integrates and reviews each phase on the main checkout in plan order.
- The Coordinator waits round-robin while several jobs are active. With more than four active jobs, a worker question can expire before it is answered.
- Wave mechanics live in `../server/src/refract/skills/coordinating-multi-model-work/references/waves.md`.

## Skills

The daemon serves these skills over MCP, so the plugin ships no skill files. Claude Code lists them as `plugin_refract_refract:<skill>`.

- `using-refract`: entry point; decides when coordination applies.
- `coordinating-multi-model-work`: Refract lifecycle, Git ownership, review, handover.
- `brainstorming`, `writing-plans`, `executing-plans`, `executing-plans-autonomously`: the three gates and full-plan autonomous execution.
- `verifying-before-completion`: process discipline.
- `debugging-with-runtime-evidence`: diagnosis from runtime logs before a fix.
- `using-git-worktrees`: optional isolated workspace before registration.

## Layout

```text
.claude-plugin/  Claude Code plugin manifest
.mcp.json        MCP connection to the daemon
assets/          plugin logo
hooks/           SessionStart hook that loads the coordinator context
tests/           contract tests (`tests/run.sh`)
```

## Development

```bash
tests/run.sh
```

Runs the hook and contract tests, then `claude plugin validate` when the CLI is available. Versions are bumped by
`scripts/bump_version.py`, which updates every file that holds one; the tests
assert they match.

## License

MIT
