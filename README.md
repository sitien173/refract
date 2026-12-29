# Refract 5.0.12

<p align="center">
  <img src="docs/images/hero.webp" alt="One beam of light enters a glass prism and leaves as four colored beams, each one ending at its own terminal window" width="100%">
</p>

<p align="center">
  <strong>Plan with one coding agent. Implement and review with the agents you choose.</strong>
</p>

<p align="center">
  <a href="https://github.com/sitien173/refract/actions/workflows/server-rs.yml"><img src="https://github.com/sitien173/refract/actions/workflows/server-rs.yml/badge.svg" alt="Server tests"></a>
  <a href="https://github.com/sitien173/refract/actions/workflows/plugin.yml"><img src="https://github.com/sitien173/refract/actions/workflows/plugin.yml/badge.svg" alt="Plugin validation"></a>
  <a href="https://github.com/sitien173/refract/releases/latest"><img src="https://img.shields.io/github/v/release/sitien173/refract" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue.svg" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#dashboard">Dashboard</a> ·
  <a href="#configuration">Configuration</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#documentation">Documentation</a>
</p>

Refract turns Claude Code into a Coordinator for your other coding agents. You agree on a design and a plan with the Coordinator. It hands the code to a host agent or a worker CLI, sends the result to a reviewer in a separate context, and verifies each phase before any phase that depends on it starts.

It has two parts: a **plugin** for Claude Code with the workflow, and a **local daemon** that runs Codex, Claude Code, Pi, and Antigravity CLIs as durable jobs.

## Why Refract

| Benefit | How Refract does it |
| --- | --- |
| **The author is not the only reviewer** | A reviewer in a separate context checks the quality. Under Executor `hybrid`, `/code-review` uses a Claude model, also when a Claude model wrote the code. Under `external`, the review can use another vendor: `submit(review_of=...)` excludes the backend and model that wrote the code. |
| **One failed CLI does not stop the work** | Each agent has an ordered list of targets. The daemon retries a replay-safe failure or falls back to the next target. |
| **Work survives a restart** | Jobs, sessions, results, and plan boards stay in a local SQLite store. An interrupted job can be retried. |
| **You can go back** | Checkpoints snapshot the project files for review diffs and restores, with or without Git. |
| **You stay in control** | Workers ask questions during a job. You see every job, question, and plan in one dashboard. |

## How it works

<p align="center">
  <img src="docs/images/three-gates.webp" alt="Loose strands of light pass through three glass gates labeled Plan, Execute, and Review, and leave as one clean beam" width="100%">
</p>

| Gate | What happens | What you get |
| --- | --- | --- |
| **Plan** | The Coordinator clarifies your intent, compares the trade-offs, and splits the work into phases. | `DESIGN.md` and `PLAN.md` in `docs/plans/<slug>/` |
| **Execute** | A Claude Code host agent or an external worker CLI implements each phase inside its claimed files. | A checkpoint and the notes of the worker |
| **Review** | The Coordinator checks the phase against its specification. A reviewer in a separate context then checks the quality, as the review strategy sets: each phase, big phases, the whole plan, or none. | An accepted phase, or findings to fix |

Small, low-risk work that stays in one component skips the gates and runs directly.

### Parallel waves

<p align="center">
  <img src="docs/images/parallel-waves.webp" alt="Three parallel lanes of work join at a glass checkpoint ring, then two more lanes start and join at a second ring" width="100%">
</p>

Phases can declare what they depend on. Phases that do not depend on each other run at the same time, as one wave in one project directory. File claims keep them apart, and Refract validates no phase until every job of the wave ends.

## Quick start

**You need:**

- Claude Code, as the plugin host.
- At least one worker CLI on `PATH`: `codex`, `claude`, `pi`, or `agy`.
- Windows on x86_64, or macOS or Linux on x86_64 or arm64. Linux needs glibc 2.35 or newer.

Git is optional.

### 1. Install the server

Linux and macOS:

```bash
curl -fsSL https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.sh | sh
```

Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.ps1 | iex
```

The script checks the SHA-256 of the latest release, installs `refract` in `~/.refract/bin`, and adds that directory to `PATH`. Open a new terminal afterwards.

### 2. Install the plugin

```bash
refract install -p claude
```

Add `--dry-run` to print the commands without running them.

### 3. Set up your workers

Start Claude Code and run:

```text
/refract:setting-up-refract
```

It scans your worker CLIs and writes `~/.refract/config.toml` with you. To write the file by hand, see [Configuration](#configuration).

### 4. Check and start the daemon

```bash
refract doctor
refract serve
```

To start the daemon at login, run `refract service install` instead of `refract serve`. The plugin also starts the daemon when a session opens and it is not running.

### 5. Build something

```text
/refract:brainstorming Add rate limiting to the public API
```

| Command | Purpose |
| --- | --- |
| `/refract:using-refract` | Route a request to direct work or to the full gate. |
| `/refract:brainstorming <idea>` | Clarify intent and trade-offs, then write a design. |
| `/refract:writing-plans <design>` | Turn a confirmed design into a phase plan. |
| `/refract:executing-plans [target]` | Run one wave of phases through all three gates. |
| `/refract:executing-plans-autonomously [target]` | Run every wave through the final audit without a pause. |
| `/refract:remember [text]` | Keep a preference or decision for later sessions. |

## Dashboard

Open `http://127.0.0.1:8765/dashboard/` while the daemon runs.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/dashboard-dark.webp">
    <img src="docs/images/dashboard-light.webp" alt="The Refract dashboard overview with one pending worker question, two running jobs, and one open plan board" width="100%">
  </picture>
</p>

- **Overview** puts what waits for you first: worker questions, session questions, and jobs near their timeout.
- **Jobs** shows live transcripts, attempts, and results. Cancel, retry, or answer a job here.
- **Boards** shows each plan with its phases, posts, and checkpoint diffs.
- **Memory** lists the preferences and decisions that Refract keeps for later sessions.
- **Quotas** in the sidebar show the Claude, Codex, and Antigravity usage of your local logins. Set `REFRACT_QUOTA_PROBE=0` to turn the probes off.

### Inside Claude Code

The plugin also opens a Refract pane beside the chat at the first Refract tool call. It shows the current phase, the Coordinator checklist, blockers, active jobs, and the live transcript of one job. If you close the pane, run `/refract-pane` to open it again.

| Plugin option | Values |
| --- | --- |
| `theme` | `auto`, `dark`, `light` |
| `motion` | `full`, `reduced` |
| `terminalView` | `text`, `braille` |

The map in the pane is adapted from [lot-map](https://github.com/alexeyw/lot-map) under the MIT license.

## Configuration

A **target** is one worker CLI with fixed settings. A **profile** maps agent names to targets, in fallback order. This is a small `~/.refract/config.toml`:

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

The plugin uses four agents. To add one, map a new name in a profile.

| Agent | Use |
| --- | --- |
| `worker` | Repository changes |
| `review` | Independent verification of a change |
| `advise` | Read-only analysis and second opinions |
| `general` | Anything else |

[`server/config.v4.toml`](server/config.v4.toml) shows every key. The [server guide](server/README.md#configuration) explains them, with [route strategies](server/README.md#route-strategy) and [reasoning overrides](server/README.md#reasoning-overrides).

### Security

The daemon binds `127.0.0.1` by default.

- **MCP authentication** is off by default. Set `mcp_auth = true` under `[daemon]` and restart the daemon to require a bearer token on `/mcp`. Then export the token before you start Claude Code:

  ```bash
  export REFRACT_TOKEN="$(cat ~/.refract/mcp_token)"
  ```

- **Remote access** is off by default. A host that is not loopback needs `remote_access = true` under `[daemon]`. Remote clients then need the token.
- **Credentials** go in the login of each CLI or in the `env` of a target, never in `args`. Refract copies the other target settings into job records.

> [!WARNING]
> The daemon serves plain HTTP, which exposes the token and the session cookie on the network. For remote access, use a VPN or an SSH tunnel. Read [Remote access](server/README.md#remote-access) before you turn it on or put a reverse proxy in front of the daemon.

### Turn Refract off for a session

```bash
REFRACT_DISABLE=1 claude -p "Summarize this repository"
```

## Architecture

<p align="center">
  <img src="docs/images/architecture.webp" alt="The Coordinator and the dashboard connect to the Refract daemon, which stores data in SQLite and checkpoints and connects to the Codex, Claude Code, Pi, and Antigravity CLIs" width="100%">
</p>

The Coordinator calls the daemon over MCP, and the dashboard calls its HTTP API. The daemon resolves each job to the targets of its profile, queues it, and runs the worker CLI in the project directory. SQLite holds the jobs and plan boards. Workers send questions, progress steps, and board posts back through the HTTP API. Refract restores project files only when the Coordinator asks.

<details>
<summary><strong>Follow one job through the daemon</strong></summary>

<br>

<p align="center">
  <img src="docs/images/job-flow.webp" alt="One beam of light passes through six glass stages labeled Submit, Route, Queue, Run, Settle, and Collect" width="100%">
</p>

1. **Submit:** the Coordinator sends an agent name, a prompt, and an optional plan phase.
2. **Route:** the daemon resolves the profile to an ordered list of targets.
3. **Queue:** the job waits for a free slot.
4. **Run:** the worker CLI does the work. For a plan phase, it reads its prompt from the plan board and posts its notes there.
5. **Settle:** the daemon stores the result. When a failed attempt is replay-safe, it retries or falls back to the next target inside the same job.
6. **Collect:** the Coordinator reads the result with `wait` and reviews a checkpoint diff.

</details>

## Documentation

| Guide | Content |
| --- | --- |
| [Server guide](server/README.md) | Configuration, CLI, MCP tools, dashboard, remote access |
| [Plugin guide](plugin/README.md) | Host setup, executors, plan board, skills, updates |
| [Backend CLI arguments](server/CLI_ARGUMENTS.md) | Flags that each backend accepts and flags that Refract owns |
| [Changelog](CHANGELOG.md) | Changes in each release |

To upgrade an older install, see [Move from the Python server](server/README.md#move-from-the-python-server), [Upgrading from 3.x](server/README.md#upgrading-from-3x), or [Upgrading from 5.x](server/README.md#upgrading-from-5x).

## Development

```text
plugin/     host plugin: skills, hooks, contract tests
server-rs/  daemon, CLI, and MCP tools in Rust; the shipped server
server/     black-box and repository tests, server docs, dashboard source in web/
scripts/    install scripts and release tooling
docs/       images and design plans
```

```bash
# Check after an edit: about 30 s after the first build
bash scripts/run_test_gates.sh fast

# Every offline check: about 11 min
bash scripts/run_test_gates.sh broad

# Rust server
cargo build --manifest-path server-rs/Cargo.toml
cargo test --manifest-path server-rs/Cargo.toml

# Black-box and repository tests, after cargo build
(cd server && uv sync --all-extras && uv run pytest -n auto -q)

# Plugin contract tests
plugin/tests/run.sh

# Dashboard checks
(cd server/web && pnpm install && pnpm run typecheck && pnpm run lint && pnpm exec vitest run)
```

Read [`CONTRIBUTING.md`](CONTRIBUTING.md) before you write code. [`AGENTS.md`](AGENTS.md) lists the repository conventions.

## License

[MIT](LICENSE)

<sub>The illustrations are AI-generated. The dashboard screenshot shows demo data.</sub>
