---
layout: default
title: Getting started
nav_order: 2
---

# Getting started

## 1. Install the server

```bash
uv tool install "refract @ git+https://github.com/sitien173/refract#subdirectory=server"
```

## 2. Configure targets and profiles

Create `~/.refract/config.toml`. Start from [`server/config.v3.toml`](https://github.com/sitien173/refract/blob/main/server/config.v3.toml), which shows every supported key:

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

## 3. Check and start the daemon

```bash
refract doctor
refract serve
```

`refract doctor` exits 0 when the state directory is writable and every target executable resolves. The daemon listens on `http://127.0.0.1:8765/mcp`.

## 4. Connect your agent

Register the daemon as an MCP server in the agent you use as the Coordinator. For Claude Code:

```bash
claude mcp add --transport http refract http://127.0.0.1:8765/mcp
```

Add `--scope user` to make it available in every project. Other MCP clients take the same URL in their own configuration. Refract does not start itself; run `refract serve` before you start the agent, or run it as a service.

## 5. Job workflows

Each job runs one workflow. A profile maps workflows to targets.

| Workflow | Use |
| --- | --- |
| `implement` | Repository changes |
| `review` | Independent verification of a change |
| `consult` | Read-only analysis and second opinions |
| `other` | Anything else; requires an explicit mapping and never falls back |

Source: [README.md](https://github.com/sitien173/refract/blob/main/README.md)
