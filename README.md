# Refract 4.1.5

[![tests](https://github.com/sitien173/refract/actions/workflows/server.yml/badge.svg)](https://github.com/sitien173/refract/actions/workflows/server.yml)

[![Validate](https://github.com/sitien173/refract/actions/workflows/plugin.yml/badge.svg)](https://github.com/sitien173/refract/actions/workflows/plugin.yml)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Plan with one coding agent, implement and review with others.

Refract runs coding work through three gates: **Plan, Execute, Review**. Your interactive agent acts as the Coordinator. It brainstorms and plans with you, hands implementation and independent review to worker CLIs, and keeps ownership of every Git commit and verification step.

## Overview

Refract has two parts:

- **Plugin** in [`plugin/`](plugin): skills, slash commands, and a SessionStart hook for Claude Code, Antigravity, Codex, and Pi.
- **Server** in [`server/`](server): a local daemon that queues jobs, routes them to worker CLIs, and exposes them over MCP and a web dashboard.

### Architecture

![Refract system architecture](docs/diagrams/refract_system_architecture.svg)

The Coordinator calls the daemon over MCP. The dashboard and `refract tui` call its HTTP API. The runtime loads the config files, stores jobs in SQLite, and queues them through the scheduler and the target executor to worker CLIs. Workers send questions and progress steps back through the HTTP API.

### Data flow

![Refract data flow](docs/diagrams/refract_data_flow_diagram.svg)

Each job moves through six steps: submit, route, queue, run, settle, and collect. When a failed attempt is replay-safe, the daemon retries it or falls back to the next target inside the same job.

### Features

- **Three-gate workflow.** Brainstorm a design, write a phase plan, then execute and review each phase.
- **Four worker backends.** Route jobs to Codex, Claude Code, Pi, or Antigravity CLIs.
- **Agents and rules.** Define worker roles in `~/.refract/agents` and shared instructions in `~/.refract/rules`. Refract adds them to every backend run.
- **Profiles with fallback.** Map each agent to an ordered list of targets. A circuit breaker skips unhealthy targets.
- **Independent review.** Profiles can send review to a different target from implementation. `submit(review_of=...)` excludes the backend and model that wrote the code.
- **Reasoning overrides.** Set the reasoning level on a target, on a profile agent entry, or on one job with `submit(reasoning=...)`.
- **Parallel waves.** Plan phases can declare dependencies. Independent phases run in separate Git worktrees.
- **Durable jobs.** Jobs, sessions, and results persist in a local SQLite store. Jobs running during a restart are marked `interrupted` and can be retried.
- **Worker questions and steps.** A worker can ask the Coordinator a question mid-job with `refract ask` and post a live progress checklist with `refract update-steps`.
- **Live dashboard.** Overview, Jobs, Insights, Targets, and Usage views at `http://127.0.0.1:8765/dashboard/`. Watch transcripts, cancel, retry, and answer jobs.
- **Provider quotas.** The Usage view shows Claude, Codex, and Antigravity quota windows from your local CLI logins. Set `REFRACT_QUOTA_PROBE=0` to turn the probes off.

### Requirements

- Python 3.12 or newer
- [uv](https://docs.astral.sh/uv/)
- Git
- At least one worker CLI on `PATH`: `codex`, `claude`, `pi`, or `agy`
- A host agent for the plugin: Claude Code, Antigravity, Codex, or Pi

## Quick start

### 1. Install the server

```bash
uv tool install "refract @ git+https://github.com/sitien173/refract#subdirectory=server"
```

### 2. Configure targets and profiles

Create `~/.refract/config.toml`. Start from [`server/config.v4.toml`](server/config.v4.toml), which shows every supported key:

```toml
schema_version = 4

[daemon]
default_profile = "base"

[[targets]]
id = "codex-code"
backend = "codex"
reasoning = "high"

[[targets]]
id = "claude-review"
backend = "claude"
model = "sonnet"
args = ["--safe-mode", "--strict-mcp-config", "--tools", "Read,Grep,Glob"]

[profiles.base]
worker-implement = "codex-code"
code-review = "claude-review"
adviser = ["claude-review", "codex-code"]
```

> [!TIP]
> In Claude Code, run `/refract:setting-up-refract` after installing the plugin. It scans your worker CLIs and writes this file with you.

### 3. Check and start the daemon

```bash
refract doctor
refract serve
```

`refract doctor` exits 0 when the state directory is writable and every target executable resolves. The daemon listens on `http://127.0.0.1:8765/mcp`.

`refract tui` opens a terminal UI for live observability with five tabs: Overview (default; running workers, steps, latest output, and cancel, retry, or answer actions), Jobs (list, filter, live transcripts, and job actions), Events (live daemon job events), Insights (usage stats over 1, 7, 30, or 365 days), and Daemon (target health, `doctor` output, and start, stop, force stop, or restart). To install the `tui` extra and run it:

```bash
uv tool install "refract[tui] @ git+https://github.com/sitien173/refract#subdirectory=server"
refract tui
```

### 4. Install the plugin

Run `refract install` with the host you use:

```bash
refract install -p claude
refract install -p claude,codex,pi
refract install -p all
```

`-p` takes `claude`, `codex`, `agy`, `agy-ide`, `pi`, or `all`. Pass a comma list or repeat the flag. `all` means every host CLI found on PATH, plus `agy-ide` when the Antigravity IDE is present. Add `--dry-run` to print the planned commands without running them. Use `refract uninstall -p <host>` to remove the plugin. See the Installing section of [`plugin/README.md`](plugin/README.md) for scopes and sources.

For the standalone Antigravity IDE, which has no plugin CLI, `refract install -p agy-ide` copies the plugin (cloned from GitHub, or from a local clone passed with `--source /path/to/refract`) into `~/.gemini/config/plugins/refract/`. This is the one host where Refract writes files into your home directory itself. It marks what it copies and refuses to delete a directory it did not install. Antigravity does not load plugin slash commands, so invoke the skill names instead. See the Antigravity IDE section of [`plugin/README.md`](plugin/README.md).

To install by hand, use the host's own commands.

Claude Code:

```bash
claude plugin marketplace add sitien173/refract
claude plugin install refract@refract
```

Codex:

```bash
codex plugin marketplace add sitien173/refract
codex plugin add refract@refract
```

Antigravity:

```bash
agy plugin install https://github.com/sitien173/refract
```

Pi:

```bash
pi install https://github.com/sitien173/refract
```

When the daemon is not running, the plugin's SessionStart hook starts `refract serve` in the background.

### 5. Run the workflow

| Command | Purpose |
| --- | --- |
| `/refract:brainstorm <idea>` | Clarify intent and trade-offs, then write a design. |
| `/refract:write-plan <design>` | Turn a confirmed design into a phase plan. |
| `/refract:execute-plan [target]` | Run one wave of phases through all three gates. |
| `/refract:execute-plan-all [target]` | Run every wave through final audit without pausing. |

In Pi, drop the `refract:` prefix, for example `/brainstorm`.

## Progress in Claude Code

The Refract plugin ships a Claude Code terminal mod. The Coordinator calls `refract_progress` and the band above the prompt shows its row. Up to 3 active Refract jobs in the repository also show their worker steps in that band. Each row shows its elapsed time after the step count. The Coordinator row counts from the first `refract_progress` call of a run and stops when every step is done or skipped. A worker row counts from the job's `created_at`, so it includes queue time. Desktop is not drawn. Tested with Claude Code 2.1.331. Only one mod can draw in the band above the prompt.

## Agents

Each job runs one agent. A profile maps agents to targets. The daemon creates these starter agents in `~/.refract/agents` on first start:

| Agent | Use |
| --- | --- |
| `worker-implement` | Repository changes |
| `code-review` | Independent verification of a change |
| `adviser` | Read-only analysis and second opinions |
| `general` | Anything else |

Add an agent as a Markdown file in `~/.refract/agents` or `<repo>/.refract/agents`, then map it in a profile. The starter rules `testing`, `coding-style`, and `security` live in `~/.refract/rules`. See [Agents and rules](server/README.md#agents-and-rules). To upgrade from 3.x, follow [Upgrading from 3.x](server/README.md#upgrading-from-3x).

## Run without Refract

Set `REFRACT_DISABLE=1` to skip the daemon check and tell the host agent to ignore Refract for that session:

```bash
REFRACT_DISABLE=1 claude -p "Summarize this repository"
```

## MCP authentication

MCP bearer authentication is off by default (`[daemon] mcp_auth = false`). Set `mcp_auth = true` under `[daemon]` in `~/.refract/config.toml` and restart the daemon to require `Authorization: Bearer <token>` on `/mcp`. The daemon creates `~/.refract/mcp_token` once (`0600` on POSIX; folder ACL on Windows), reuses it across restarts, and publishes `mcp_token` in `~/.refract/daemon.json` while keeping `/ask` and `/dashboard` unaffected.

- **Claude Code:** export `REFRACT_TOKEN="$(cat ~/.refract/mcp_token)"` before starting Claude Code (`plugin/.mcp.json` sends `Authorization: Bearer ${REFRACT_TOKEN:-}`).
- **Pi:** the Pi extension reads `~/.refract/mcp_token` (or `REFRACT_TOKEN` if set) automatically.
- **Codex:** keep `mcp_auth = false` with the plugin `.mcp.json`, or configure a manual `[mcp_servers.refract]` entry with `bearer_token_env_var = "REFRACT_TOKEN"` in `~/.codex/config.toml` and export `REFRACT_TOKEN`.
- **Antigravity:** `plugin/mcp_config.json` does not send auth headers; keep `mcp_auth = false`.

## Repository layout

```text
plugin/     host plugin: skills, commands, hooks, Pi extension, contract tests
server/     daemon, CLI, MCP tools, and dashboard
server/web/ dashboard source; builds into server/src/refract/dashboard_static/app
scripts/    release tooling
docs/       architecture diagrams and design plans
```

## Development

```bash
# Server tests
cd server && uv sync --all-extras && uv run pytest

# Plugin contract tests
plugin/tests/run.sh

# Dashboard checks
cd server/web && pnpm install && pnpm run typecheck && pnpm run lint && pnpm exec vitest run
```

See [`AGENTS.md`](AGENTS.md) for repository conventions.

## Documentation

- [Plugin guide](plugin/README.md): host setup, disabling Refract, updates, skills
- [Server guide](server/README.md): configuration, CLI, MCP tools, dashboard
- [Backend CLI arguments](server/CLI_ARGUMENTS.md): flags each backend accepts and which ones Refract owns
- [Changelog](CHANGELOG.md)
