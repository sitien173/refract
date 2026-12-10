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

In Pi, drop the `refract:` prefix: `/brainstorm`, `/write-plan`, `/execute-plan`, `/execute-plan-all`.

## Agents

Each job runs one agent. An agent is a name that a profile maps to targets. The Refract plugin uses these agents:

| Agent | Use |
| --- | --- |
| `impl` | Repository changes |
| `review` | Independent verification of a change |
| `advise` | Read-only analysis and second opinions |
| `general` | Anything else |

The Coordinator sends all worker instructions in the prompt. To add an agent, map a new name in a profile. See [Agents](configuration.html#agents).

## Run without Refract

Set `REFRACT_DISABLE=1` to skip the daemon check and tell the host agent to ignore Refract for that session:

```bash
REFRACT_DISABLE=1 claude -p "Summarize this repository"
```

Source: [README.md](https://github.com/sitien173/refract/blob/main/README.md), [plugin/README.md](https://github.com/sitien173/refract/blob/main/plugin/README.md)
