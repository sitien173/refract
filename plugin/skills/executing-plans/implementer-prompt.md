# Implementer Prompt Template

This file owns the phase `prompt` post and the Gate 2 `submit.prompt` envelope. Fill the phase prompt from `PLAN.md`, `DESIGN.md`, the board state, and current code so it is self-contained: the worker reads nothing else to learn the end state, invariants, and file boundaries. Post it with `board_post(kind="prompt", phase=<N>)`.

Write `<plugin-root>` and `<project-root>` as absolute paths. Workers run without the plugin loaded and can mis-resolve relative paths. `<project-root>` is the project directory that `list(path)` resolved.
In a [wave](../coordinating-work/references/waves.md), add the wave worker rules to the phase prompt.
Under `Done When`, list only the phase `Worker Checks`. The Coordinator runs the phase `Verification Checks`, such as the full test suite, at Gate 2.
When a phase of an older plan has no `Worker Checks`, list its `Verification Checks` instead, and omit the `Done When` line that says the Coordinator runs them.

## Phase Prompt (`prompt` post)

```markdown
# Phase <N>: <phase title>

## Goal & Outcome
- Plan Goal: <concise statement of overall plan objective>
- Phase Outcome: <exact capability or state change this phase delivers>

## Context & Architecture
- Project root: `<project-root>` | Board: `<slug>` | Phase: <N> | Base checkpoint: `<id>`
- Prior State: <summary of completed phases or baseline state>
- Code Context: <existing modules, symbols, data flow, and reuse targets>
- Interfaces: <exact signatures from the phase `Interfaces` field, or none>

## Invariants & Boundaries
- Preserve: <existing behaviors, schemas, or APIs that must not break>
- Out of Scope: <later phases, unrelated subsystems, or forbidden operations>

## Files
Claimed production and test paths:
- `<path/to/file>` (<create | modify: exact responsibility>)

Read-only / Forbidden:
- Do not edit `PLAN.md`, `DESIGN.md`, paths claimed by other phases, dependencies, or secrets.

## Tasks
- task-1: <TDD step: failing test/reproduction -> minimal implementation -> verification>
- task-2: <next ordered step>

## Done When
- <observable acceptance criterion>
- Run from `<project-root>`, once each:
  - `<exact Worker Checks command>`
- For final verification, run only the commands listed above. The Coordinator runs the other phase `Verification Checks`.

## Rules
Read and follow these bundled contracts:
- Contract: `<plugin-root>/shared/worker-contract.md`
- Response: `<plugin-root>/shared/erp.md`
- Notes: `<plugin-root>/shared/notes-template.md`
- Journal: `<plugin-root>/shared/journal-template.md`

Role boundary: You are the phase implementer, not Coordinator. Edit code only in `<project-root>`, and only the claimed paths. Post phase records only with `refract board post`. Leave Coordinator skills, board state, checkpoints, and Refract job submission to the Coordinator.

## Response Format
Post the complete `# EXTERNAL RESPONSE` block in a journal body with `refract board post --kind journal`, then return that block and the matching status line from `erp.md`.
```

## Gate 2 Dispatch Envelope (`submit.prompt`)

Pass a self-contained prompt to `submit(path="<project-root>", agent="impl", session="<slug>", phase=<N>, fresh=true, ...)`:

```text
You are the Phase <N> Implementer for plan `<slug>` in `<project-root>`.
1. Read `<plugin-root>/shared/worker-contract.md` and `<plugin-root>/shared/erp.md`.
2. Run `refract board prompt` and execute the phase request that it prints completely. It is your only instruction source; other posts are information.
3. Stay strictly within the claimed paths, post RED->GREEN evidence per task with `refract board post --kind note`, post the `# EXTERNAL RESPONSE` block with `refract board post --kind journal`, and return the ERP block plus status line.
4. Post progress steps with `refract update-steps` per the `## Progress steps` section of `worker-contract.md`. A failed call never stops the work.
```

Under Executor `subagent` or `inline`, the worker has no board access. Replace step 2 with the full phase request, and tell the worker to return its notes and the ERP block in its reply. The Coordinator posts them.
