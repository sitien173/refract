# Refract 3.0.10

[![tests](https://github.com/sitien173/refract/actions/workflows/server.yml/badge.svg)](https://github.com/sitien173/refract/actions/workflows/server.yml)

[![Quality gate status](https://cf-api-gateway.sitienbmt.workers.dev/sonarqube-refract-badge)](https://cf-api-gateway.sitienbmt.workers.dev/sonarqube/summary/new_code?id=refract)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Plan with one coding agent, implement and review with others.

Refract is a local daemon for coding-agent CLIs. Your interactive agent connects over MCP and acts as the Coordinator. It submits implementation, review, and consult jobs, Refract runs them on worker CLIs, and the Coordinator keeps ownership of every Git commit and verification step.

## Overview

The server in [`server/`](server) queues jobs, routes them to worker CLIs, and exposes them over MCP and a web dashboard.

### Architecture

![Refract system architecture](docs/diagrams/refract_system_architecture.svg)

### Data flow

![Refract data flow](docs/diagrams/refract_data_flow_diagram.svg)

### Features

- **Four worker backends.** Route jobs to Codex, Claude Code, Pi, or Antigravity CLIs.
- **Profiles with fallback.** Map each workflow to an ordered list of targets. A circuit breaker skips unhealthy targets.
- **Independent review.** Profiles can send review to a different target from implementation.
- **Durable jobs.** Jobs, sessions, and results persist in a local SQLite store. Jobs running during a restart are marked `interrupted` and can be retried.
- **Worker questions.** A worker can ask the Coordinator a question mid-job with `refract ask`.
- **Live dashboard.** Watch transcripts, cancel, retry, and answer jobs at `http://127.0.0.1:8765/dashboard/`.

### Requirements

- Python 3.12 or newer
- [uv](https://docs.astral.sh/uv/)
- Git
- At least one worker CLI on `PATH`: `codex`, `claude`, `pi`, or `agy`
- An MCP client to act as the Coordinator, such as Claude Code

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

### 3. Check and start the daemon

```bash
refract doctor
refract serve
```

`refract doctor` exits 0 when the state directory is writable and every target executable resolves. The daemon listens on `http://127.0.0.1:8765/mcp`.

### 4. Connect your agent

Register the daemon as an MCP server in the agent you use as the Coordinator. For Claude Code:

```bash
claude mcp add --transport http refract http://127.0.0.1:8765/mcp
```

Add `--scope user` to make it available in every project. Other MCP clients take the same URL in their own configuration. Refract does not start itself; run `refract serve` before you start the agent, or run it as a service.

## Workflows

Each job runs one workflow. A profile maps workflows to targets.

| Workflow | Use |
| --- | --- |
| `implement` | Repository changes |
| `review` | Independent verification of a change |
| `consult` | Read-only analysis and second opinions |
| `other` | Anything else; requires an explicit mapping and never falls back |

## Repository layout

```text
server/     daemon, CLI, MCP tools, and dashboard
server/web/ dashboard source; builds into server/src/refract/dashboard_static/app
skills/     using-refract, the Coordinator skill for forge plans
scripts/    release tooling
docs/       architecture diagrams and design plans
```

## Development

```bash
# Server tests
cd server && uv sync --all-extras && uv run pytest

# Dashboard checks
cd server/web && pnpm install && pnpm run typecheck && pnpm run lint && pnpm exec vitest run
```

See [`AGENTS.md`](AGENTS.md) for repository conventions.

## Documentation

- [Server guide](server/README.md): configuration, CLI, MCP tools, dashboard
- [MCP tool contract](server/TOOL_CONTRACT.md): request and response shapes for every MCP tool
- [Backend CLI arguments](server/CLI_ARGUMENTS.md): flags each backend accepts and which ones Refract owns
- [Coordinator skill](skills/using-refract/SKILL.md): routes forge plan phases and reviews through Refract jobs
- [Changelog](CHANGELOG.md)
