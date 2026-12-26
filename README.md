# Refract 5.0.10

[![tests](https://github.com/sitien173/refract/actions/workflows/server-rs.yml/badge.svg)](https://github.com/sitien173/refract/actions/workflows/server-rs.yml)

[![Validate](https://github.com/sitien173/refract/actions/workflows/plugin.yml/badge.svg)](https://github.com/sitien173/refract/actions/workflows/plugin.yml)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Plan with one coding agent, implement and review with others.

Refract runs coding work through three gates: **Plan, Execute, Review**. Your interactive agent acts as the Coordinator. It brainstorms and plans with you, hands implementation to a host agent or a worker CLI and independent review to worker CLIs, and keeps ownership of every checkpoint, the optional end commit, and every verification step.

## Overview

Refract has two parts:

- **Plugin** in [`plugin/`](plugin): skills, slash commands, and hooks for Claude Code.
- **Server** in [`server-rs/`](server-rs): a local daemon that queues jobs, routes them to worker CLIs, and exposes them over MCP and a web dashboard.

### Architecture

![Refract system architecture](docs/diagrams/refract_system_architecture.svg)

The Coordinator calls the daemon over MCP. The dashboard calls its HTTP API. The runtime loads the config files, stores jobs and plan boards in SQLite, and queues jobs through the scheduler and the target executor to worker CLIs. Workers edit the project files. They send questions and progress steps, and read and post board entries, through the HTTP API. The runtime captures the project files into the checkpoint store and restores them only when the Coordinator asks.

### Data flow

![Refract data flow](docs/diagrams/refract_data_flow_diagram.svg)

Each job moves through six steps: submit, route, queue, run, settle, and collect. For a plan phase, the Coordinator posts the phase prompt to the board and submits the job with `phase`. The worker reads that prompt with `refract board prompt` and posts its notes to the board. The Coordinator collects the result with `wait` and reviews a checkpoint diff. When a failed attempt is replay-safe, the daemon retries it or falls back to the next target inside the same job.

### Features

- **Three-gate workflow.** Brainstorm a design, write a phase plan, then execute and review each phase. Work that needs no plan runs directly.
- **Host agents on the board.** By default, a Claude Code teammate or sub-agent implements each phase. The plugin hooks give it a job, so it uses the plan board like a worker CLI.
- **Four worker backends.** Route jobs to Codex, Claude Code, Pi, or Antigravity CLIs.
- **Agents.** Name worker roles in your profiles. The Coordinator sends the worker instructions in each prompt.
- **Profiles with fallback.** Map each agent to an ordered list of targets. A circuit breaker skips unhealthy targets.
- **Independent review.** Profiles can send review to a different target from implementation. `submit(review_of=...)` excludes the backend and model that wrote the code.
- **Reasoning overrides.** Set the reasoning level on a target, on a profile agent entry, or on one job with `submit(reasoning=...)`.
- **Parallel waves.** Plan phases can declare dependencies. Independent phases run at the same time in one project directory. File claims keep the phases apart, and no phase is validated until every wave job ends.
- **Plan board.** Each plan has a board in the daemon with its state, phases, file claims, posts, and checkpoints. The project keeps only `docs/plans/<slug>/DESIGN.md` and `PLAN.md`. Workers read their phase prompt and post notes with `refract board`.
- **Git optional.** Refract runs in a Git repository or in a plain directory. Server checkpoints snapshot the project files for review diffs and restores, and a plan in a Git project can end with one commit.
- **Durable jobs.** Jobs, sessions, and results persist in a local SQLite store. Jobs running during a restart are marked `interrupted` and can be retried.
- **Worker questions and steps.** A worker can ask the Coordinator a question mid-job with `refract ask` and post a live progress checklist with `refract update-steps`.
- **Live dashboard.** Overview and Jobs views at `http://127.0.0.1:8765/dashboard/`. Overview shows running work, items that need attention, and your plan boards. Watch transcripts, view Coordinator progress, cancel, retry, and answer jobs.
- **Provider quotas.** The dashboard top bar shows Claude, Codex, and Antigravity quota windows from your local CLI logins. Set `REFRACT_QUOTA_PROBE=0` to turn the probes off.

### Requirements

- Windows on x86_64, or macOS or Linux on x86_64 or arm64. Linux needs glibc 2.35 or newer.
- Git is optional. Inside a Git repository, Refract uses its root as the project.
- At least one worker CLI on `PATH`: `codex`, `claude`, `pi`, or `agy`
- Claude Code as the plugin host

## Quick start

### 1. Install the server

On Linux and macOS:

```bash
curl -fsSL https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.ps1 | iex
```

The script downloads the `refract` binary of the latest release, checks its SHA-256, installs it in `~/.refract/bin`, and adds that directory to `PATH`. Open a new terminal afterwards. To move from the Python server, see [Move from the Python server](server/README.md#move-from-the-python-server).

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
worker = "codex-code"
review = "claude-review"
advise = ["claude-review", "codex-code"]
```

> [!TIP]
> In Claude Code, run `/refract:setting-up-refract` after installing the plugin. It scans your worker CLIs and writes this file with you.

### 3. Check and start the daemon

```bash
refract doctor
refract serve
```

`refract doctor` exits 0 when the state directory is writable and every target executable resolves. The daemon listens on `http://127.0.0.1:8765/mcp`.

To start the daemon at login, run `refract service install` instead of `refract serve`. See [Start at login](server/README.md#start-at-login).

### 4. Install the plugin

Install the Claude Code plugin:

```bash
refract install -p claude
```

`-p` accepts `claude` or `all`. Add `--dry-run` to print the planned commands. Use `refract uninstall -p claude` to remove the plugin.

To install by hand:

```bash
claude plugin marketplace add sitien173/refract
claude plugin install refract@refract
```

Every session then starts as Coordinator. The SessionStart hook starts `refract serve` in the background when the daemon is not running.

### 5. Run the workflow

| Command | Purpose |
| --- | --- |
| `/refract:using-refract` | Route a request: direct work or the full gate, and the skills that apply. |
| `/refract:brainstorming <idea>` | Clarify intent and trade-offs, then write a design. |
| `/refract:writing-plans <design>` | Turn a confirmed design into a phase plan. |
| `/refract:executing-plans [target]` | Run one wave of phases through all three gates. |
| `/refract:executing-plans-autonomously [target]` | Run every wave through final audit without pausing. |

## Progress in Claude Code

The Refract plugin ships a Claude Code mod that opens a Refract pane beside the chat. The pane opens at the first Refract tool call or `refract_progress` call of a session. It does not open in a Refract worker session. If you close the pane, it stays closed until you run `/refract-pane`.

The pane shows these parts:

- A map of the Refract stations. Each submitted job travels from the Coordinator core to its agent and gate. A worker question and a board post that mentions the Coordinator travel back to You. Board writes, posts, and checkpoints show at Plan or Execute. The map is adapted from [lot-map](https://github.com/alexeyw/lot-map) under the MIT license.
- A `Now` block at the top with the current phase, the Coordinator step in progress, the running agents with their target, phase, and step, and the blockers: a `BLOCKED` board with its next action, blocked phases, failed steps, and open worker questions. A question shows its agent and job ID, never its text. With no blocker, the block shows `Blockers None reported`.
- An update line, such as `Updated 12s ago · job list checked every 3s`. The line shows `Stale: no update for 9s` when more than 2.5 poll intervals pass without a new job list. When the daemon stops answering, the pane says that job rows and the plan board stopped updating, and names `refract status` and `refract serve`.
- The Coordinator checklist from `refract_progress`, headed `Coordinator steps`, with counts such as `6 of 8 steps done · 2h37m elapsed`.
- The plan board that the Coordinator works on, headed `Plan board <slug>`, with counts such as `4 of 6 phases done · revision 80`, and each phase with its status. A run of 2 or more finished phases or steps folds into one row, such as `✓ Phases 1 to 5 done`, which its `▸` button opens. When Coordinator steps name board phases, such as `Phase 1: Store`, the pane merges the checklist and the board into one list. A step that names a phase shows that phase with its board status. The pane follows the board of the last board tool call, or of a `submit` with `phase`, and reads it with `board_read` at each job poll. It counts the new posts that mention `role:coordinator` or `all`, and a Coordinator `board_read` clears the count. It never shows post text.
- Up to 8 active Refract jobs of the project, with their board phase, steps, and elapsed time. A job with a shown board phase sits under its phase row. Select a job with its arrow button.
- The live transcript of the selected job, or of the newest active job. The pane reads it from the daemon's loopback route `/dashboard/api/jobs/<id>/output` once a second. When `refract_url` is not on loopback, the pane reads the daemon address from `~/.refract/daemon.json` through `hooks/refract-daemon-base.py`, which prints no token. When neither gives a loopback address, the pane shows no transcript and says how to fix it: run `refract serve` on this machine or set `refract_url` to a loopback address, then restart Claude Code.

Three plugin options change the pane: `theme` (`auto`, `dark`, or `light`), `motion` (`full` or `reduced`), and `terminalView` (`text` or `braille`). In a terminal, `text` shows the rows only and `braille` also draws the map in braille dots. The transcript stays in the mod's memory and is not written to the session state. Tested with Claude Code 2.1.351.

## Agents

Each job runs one agent. An agent is a name that a profile maps to targets. The Refract plugin uses these agents:

| Agent | Use |
| --- | --- |
| `worker` | Repository changes |
| `review` | Independent verification of a change |
| `advise` | Read-only analysis and second opinions |
| `general` | Anything else |

The Coordinator sends all worker instructions in the prompt. To add an agent, map a new name in a profile. See [Agents](server/README.md#agents). To upgrade from 3.x, follow [Upgrading from 3.x](server/README.md#upgrading-from-3x).

## Run without Refract

Set `REFRACT_DISABLE=1` to turn off Refract for a session. The SessionStart hook then tells the model to work directly, and the session relay hooks and the job monitor stay off:

```bash
REFRACT_DISABLE=1 claude -p "Summarize this repository"
```

## MCP authentication

MCP bearer authentication is off by default (`[daemon] mcp_auth = false`). Set `mcp_auth = true` under `[daemon]` in `~/.refract/config.toml` and restart the daemon to require `Authorization: Bearer <token>` on `/mcp`. The daemon creates `~/.refract/mcp_token` once (`0600` on POSIX; folder ACL on Windows), reuses it across restarts, and publishes `mcp_token` in `~/.refract/daemon.json` while keeping `/ask` and `/dashboard` unaffected.

- **Claude Code:** export `REFRACT_TOKEN="$(cat ~/.refract/mcp_token)"` before starting Claude Code (`plugin/.mcp.json` sends `Authorization: Bearer ${REFRACT_TOKEN:-}`).

## Remote access

`refract serve` binds `127.0.0.1` by default. A host that is not loopback needs `remote_access = true` under `[daemon]` in `~/.refract/config.toml`. The default is `false`, and without it `refract serve` exits with status 2 for such a host. There is no `--allow-remote` flag.

With `remote_access = true`, a client that is not loopback reaches the dashboard only after a login with the content of `~/.refract/mcp_token`, and reaches `/mcp` only with `Authorization: Bearer <mcp_token>`. A session lasts 7 days, and the dashboard has a **Log out** control. Delete `mcp_token` and restart the daemon to rotate the token. The worker routes `/ask`, `/steps`, `/board/*`, and `/session-ask*`, and `/dashboard/api/shutdown`, stay loopback-only. A loopback client behaves as before. See [Remote access](server/README.md#remote-access) for the full rule.

> [!WARNING]
> The daemon serves plain HTTP. Plain HTTP exposes the token and the session cookie on the network. Use a VPN, an SSH tunnel, or a reverse proxy with TLS. A reverse proxy on the same host as the daemon must send `X-Forwarded-For`, or the daemon treats every proxied client as loopback.

## Repository layout

```text
plugin/     host plugin: skills, hooks, contract tests
server-rs/  daemon, CLI, and MCP tools in Rust; the shipped server
server/     black-box and repository tests, and the server docs
server/web/ dashboard source; builds into server-rs/crates/refract/dashboard
scripts/    install scripts and release tooling
docs/       architecture diagrams and design plans
```

## Development

```bash
# Rust server
cargo test --manifest-path server-rs/Cargo.toml

# Black-box and repository tests, after cargo build
cargo build --manifest-path server-rs/Cargo.toml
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
