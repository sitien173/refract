---
layout: default
title: Workflows
nav_order: 3
---

# Workflows

## Commands

| Command | Purpose |
| --- | --- |
| `/refract:brainstorm <idea>` | Clarify intent and trade-offs; write `DESIGN.md`. |
| `/refract:write-plan <design>` | Turn a confirmed design into a phase plan. |
| `/refract:execute-plan [target]` | Run or resume one wave of phases through all three gates. |
| `/refract:execute-plan-all [target]` | Autonomously execute all waves through final audit and consolidation. |
| `/refract:debug <symptom>` | Diagnose a bug from runtime evidence before fixing it. |

In Pi, drop the `refract:` prefix: `/brainstorm`, `/write-plan`, `/execute-plan`, `/execute-plan-all`, `/debug`.

## Agents

Each job runs one agent. A profile maps agents to targets. The daemon creates these starter agents in `~/.refract/agents` on first start:

| Agent | Use |
| --- | --- |
| `worker-implement` | Repository changes |
| `code-review` | Independent verification of a change |
| `adviser` | Read-only analysis and second opinions |
| `general` | Anything else |

Add an agent as a Markdown file in `~/.refract/agents` or `<repo>/.refract/agents`, then map it in a profile. See [Agents and rules](configuration.html#agents-and-rules).

## Run without Refract

Set `REFRACT_DISABLE=1` to skip the daemon check and tell the host agent to ignore Refract for that session:

```bash
REFRACT_DISABLE=1 claude -p "Summarize this repository"
```

Source: [README.md](https://github.com/sitien173/refract/blob/main/README.md), [plugin/README.md](https://github.com/sitien173/refract/blob/main/plugin/README.md)
