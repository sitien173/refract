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

Create `~/.refract/config.toml`. Start from [`server/config.v4.toml`](https://github.com/sitien173/refract/blob/main/server/config.v4.toml), which shows every supported key:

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
impl = "codex-code"
review = "claude-review"
advise = ["claude-review", "codex-code"]
```

> In Claude Code, run `/refract:setting-up-refract` after installing the plugin. It scans your worker CLIs and writes this file with you.

## 3. Check and start the daemon

```bash
refract doctor
refract serve
```

`refract doctor` exits 0 when the state directory is writable and every target executable resolves. The daemon listens on `http://127.0.0.1:8765/mcp`.

## 4. Install the plugin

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

When the daemon is not running, the plugin's SessionStart hook starts `refract serve` in the background.

## 5. Run the workflow

| Command | Purpose |
| --- | --- |
| `/refract:brainstorm <idea>` | Clarify intent and trade-offs, then write a design. |
| `/refract:write-plan <design>` | Turn a confirmed design into a phase plan. |
| `/refract:execute-plan [target]` | Run one wave of phases through all three gates. |
| `/refract:execute-plan-all [target]` | Run every wave through final audit without pausing. |

Source: [README.md](https://github.com/sitien173/refract/blob/main/README.md)
