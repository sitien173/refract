---
layout: default
title: Workflows
nav_order: 3
---

# Workflows

## Commands

| Command | Purpose |
| --- | --- |
| `/plugin_refract_refract:brainstorming <idea>` | Clarify intent and trade-offs, then write a design. |
| `/plugin_refract_refract:writing-plans <design>` | Turn a confirmed design into a phase plan. |
| `/plugin_refract_refract:executing-plans [target]` | Run one wave of phases through all three gates. |
| `/plugin_refract_refract:executing-plans-autonomously [target]` | Run every wave through final audit without pausing. |
| `/plugin_refract_refract:debugging-with-runtime-evidence <symptom>` | Diagnose a bug from runtime evidence before fixing it. |

## Job workflows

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

Source: [README.md](https://github.com/sitien173/refract/blob/main/README.md), [plugin/README.md](https://github.com/sitien173/refract/blob/main/plugin/README.md)
