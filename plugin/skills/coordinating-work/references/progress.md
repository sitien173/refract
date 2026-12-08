# Progress Rules

## Owner

This file is the only owner of Coordinator progress rules. The three coordinator skills link here.

## Scope

The task list carries engineering task titles only and never carries credentials or sensitive data. It is a view and never replaces Git anchors or handover state.

## Host Tool

Use the native task tool of the host, such as the Claude Code task tools. When the host has no native task tool, skip the list.

In Claude Code, when `mcp__refract__refract_progress` (`refract_progress`) is available, use it instead of the native task tool. Send the full list on every call in the `{title, steps: [{title, status}]}` shape, and map `completed` to `done`. This tool exists only in Claude Code.

## Task Scope

- `executing-plans`: make one task for each phase of the current wave.
- `executing-plans-autonomously`: make one task for each remaining phase, then `Final audit` and `Consolidate`.

## Status Transitions

| Moment | Update |
|---|---|
| Phase implement job starts | Mark the phase task `in_progress`. |
| Phase finalized with `PASS` or `PASS_WITH_DEBT` | Mark the phase task done. |
| Phase ends `BLOCKED` | Keep the phase task `in_progress`; the phase report gives the reason. |
| `Final audit` starts / finishes | Mark `Final audit` `in_progress`, then done when the audit finishes. |
| `Consolidate` starts / finishes | Mark `Consolidate` `in_progress`, then done when consolidation finishes. |

In a multi-phase wave, mark each wave phase task `in_progress` when its implement job starts. A `requeued` phase stays `in_progress` until it finalizes with `PASS` or `PASS_WITH_DEBT`.

## Best-Effort Rule

The task list is best effort. A failed task call never sets `BLOCKED`, is never a gate condition, and never changes a gate outcome.
