# Refract 4.0.0

[![tests](https://github.com/sitien173/refract/actions/workflows/server.yml/badge.svg)](https://github.com/sitien173/refract/actions/workflows/server.yml)

[![Validate](https://github.com/sitien173/refract/actions/workflows/plugin.yml/badge.svg)](https://github.com/sitien173/refract/actions/workflows/plugin.yml)

[![Quality gate status](https://cf-api-gateway.sitienbmt.workers.dev/sonarqube-refract-badge)](https://cf-api-gateway.sitienbmt.workers.dev/sonarqube/summary/new_code?id=refract)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Plan with one coding agent, implement and review with others.

Refract runs coding work through three gates: **Plan, Execute, Review**. Your interactive agent acts as the Coordinator. It brainstorms and plans with you, hands implementation and independent review to worker CLIs, and keeps ownership of every Git commit and verification step.

## Overview

Refract has two parts:

- **Plugin** in [`plugin/`](plugin): a SessionStart hook and the MCP connection for Claude Code.
- **Server** in [`server/`](server): a local daemon that queues jobs, routes them to worker CLIs, exposes them over MCP with the Refract skills, and runs a web dashboard.

### Architecture

![Refract system architecture](docs/diagrams/refract_system_architecture.svg)

### Data flow

![Refract data flow](docs/diagrams/refract_data_flow_diagram.svg)

### Features

- **Three-gate workflow.** Brainstorm a design, write a phase plan, then execute and review each phase.
- **Four worker backends.** Route jobs to Codex, Claude Code, Pi, or Antigravity CLIs.
- **Profiles with fallback.** Map each workflow to an ordered list of targets. A circuit breaker skips unhealthy targets.
- **Independent review.** Profiles can send review to a different target from implementation.
- **Parallel waves.** Plan phases can declare dependencies. Independent phases run in separate Git worktrees.
- **Durable jobs.** Jobs, sessions, and results persist in a local SQLite store. Jobs running during a restart are marked `interrupted` and can be retried.
- **Worker questions.** A worker can ask the Coordinator a question mid-job with `refract ask`.
- **Live dashboard.** Watch transcripts, cancel, retry, and answer jobs at `http://127.0.0.1:8765/dashboard/`.

### Requirements

- Python 3.12 or newer
- [uv](https://docs.astral.sh/uv/)
- Git
- At least one worker CLI on `PATH`: `codex`, `claude`, `pi`, or `agy`
- Claude Code, the only host agent for the plugin

## Quick start

### 1. Install the server

```bash
uv tool install "refract @ git+https://github.com/sitien173/refract#subdirectory=server"
```

### 2. Configure targets and profiles

Create `~/.refract/config.toml`. Start from [`server/config.v3.toml`](server/config.v3.toml), which shows every supported key:

```toml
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
implement = "codex-code"
review = "claude-review"
consult = ["claude-review", "codex-code"]
```

> [!TIP]
> Change the `backend`, `model`, and `reasoning` values to match the worker CLIs on your `PATH`. Check each CLI's `--help` output for its valid values. Step 3 confirms that every target resolves.

### 3. Check and start the daemon

```bash
refract doctor
refract serve
```

`refract doctor` exits 0 when the state directory is writable and every target executable resolves. The daemon listens on `http://127.0.0.1:8765/mcp`.

### 4. Install the plugin

Install the plugin in Claude Code:

```bash
claude plugin marketplace add sitien173/refract
claude plugin install refract@refract
```

`refract install -p claude` runs the same commands. Add `--dry-run` to print them first, and use `refract uninstall -p claude` to remove the plugin. See the Installing section of [`plugin/README.md`](plugin/README.md) for scopes and sources.

When the daemon is not running, the plugin's SessionStart hook starts `refract serve` in the background.

Refract 3.0.10 is the last release that supports Codex, the Antigravity CLI and IDE, and Pi. Users of those hosts stay on v3.0.10. Pin the server to that tag:

```bash
uv tool install "refract @ git+https://github.com/sitien173/refract@v3.0.10#subdirectory=server"
```

Then remove the plugin from each of those hosts with the 3.0.10 CLI, for example `refract uninstall -p codex`.

### 5. Run the workflow

| Command | Purpose |
| --- | --- |
| `/plugin_refract_refract:brainstorming <idea>` | Clarify intent and trade-offs, then write a design. |
| `/plugin_refract_refract:writing-plans <design>` | Turn a confirmed design into a phase plan. |
| `/plugin_refract_refract:executing-plans [target]` | Run one wave of phases through all three gates. |
| `/plugin_refract_refract:executing-plans-autonomously [target]` | Run every wave through final audit without pausing. |
| `/plugin_refract_refract:debugging-with-runtime-evidence <symptom>` | Diagnose a bug from runtime evidence before fixing it. |

### Enable MCP skills

The daemon serves the Refract skills to Claude Code over MCP. Claude Code lists them as `plugin_refract_refract:<skill>`. If no `plugin_refract_refract:` skill is listed, MCP skills are off for your account:

- Team and Enterprise admins set `disableDirectMcpSkills=false`.
- API key and Console logins wait for the rollout.

Upgrade the plugin and the daemon together. A daemon that predates this release does not serve the skills. After each upgrade, run `refract restart`, because the daemon keeps the skill text in memory until it restarts. Run `refract update` to print the upgrade commands.

## Workflows

Each job runs one workflow. A profile maps workflows to targets.

| Workflow | Use |
| --- | --- |
| `implement` | Repository changes |
| `review` | Independent verification of a change |
| `consult` | Read-only analysis and second opinions |
| `other` | Anything else; requires an explicit mapping and never falls back |

## Run without Refract

Set `REFRACT_DISABLE=1` to skip the daemon check and tell the host agent to ignore Refract for that session:

```bash
REFRACT_DISABLE=1 claude -p "Summarize this repository"
```

## Repository layout

```text
plugin/     Claude Code plugin: SessionStart hook, MCP connection, contract tests
server/     daemon, CLI, MCP tools, Refract skills, worker contracts, and dashboard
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
