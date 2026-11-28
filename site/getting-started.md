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

> [!TIP]
> Change the `backend`, `model`, and `reasoning` values to match the worker CLIs on your `PATH`. Check each CLI's `--help` output for its valid values. Step 3 confirms that every target resolves.

## 3. Check and start the daemon

```bash
refract doctor
refract serve
```

`refract doctor` exits 0 when the state directory is writable and every target executable resolves. The daemon listens on `http://127.0.0.1:8765/mcp`.

## 4. Install the plugin

Install the plugin in Claude Code:

```bash
claude plugin marketplace add sitien173/refract
claude plugin install refract@refract
```

`refract install -p claude` runs the same commands. Add `--dry-run` to print them first, and use `refract uninstall -p claude` to remove the plugin. See the Installing section of [`plugin/README.md`](https://github.com/sitien173/refract/blob/main/plugin/README.md) for scopes and sources.

When the daemon is not running, the plugin's SessionStart hook starts `refract serve` in the background.

Refract 3.0.10 is the last release that supports Codex, the Antigravity CLI and IDE, and Pi. Users of those hosts stay on v3.0.10. Pin the server to that tag:

```bash
uv tool install "refract @ git+https://github.com/sitien173/refract@v3.0.10#subdirectory=server"
```

Then remove the plugin from each of those hosts with the 3.0.10 CLI, for example `refract uninstall -p codex`.

## 5. Run the workflow

| Command | Purpose |
| --- | --- |
| `/plugin_refract_refract:brainstorming <idea>` | Clarify intent and trade-offs, then write a design. |
| `/plugin_refract_refract:writing-plans <design>` | Turn a confirmed design into a phase plan. |
| `/plugin_refract_refract:executing-plans [target]` | Run one wave of phases through all three gates. |
| `/plugin_refract_refract:executing-plans-autonomously [target]` | Run every wave through final audit without pausing. |
| `/plugin_refract_refract:debugging-with-runtime-evidence <symptom>` | Diagnose a bug from runtime evidence before fixing it. |

If the skills do not appear in Claude Code, see [Enable MCP skills](https://github.com/sitien173/refract#enable-mcp-skills).

Source: [README.md](https://github.com/sitien173/refract/blob/main/README.md)
