# Implementer Prompt Template

This file owns the phase prompt (`phase-<NN>/prompt.md`) and the Gate 2 `submit.prompt` envelope. Fill the phase prompt from `PLAN.md`, `DESIGN.md`, `.handover.md`, and current code so it is self-contained: the worker reads nothing else to learn the end state, invariants, and file boundaries.

Write `<plugin-root>`, `<code-root>`, and `<records-root>` as absolute paths. Workers run without the plugin loaded and can mis-resolve relative paths. `<code-root>` is where the worker edits and runs code; `<records-root>` holds `docs/plans/<slug>/`.
Outside a wave, `<code-root>` and `<records-root>` are both `<repo-root>`.
In a [wave](../coordinating-work/references/waves.md), `<code-root>` is the phase worktree and `<records-root>` is the main checkout.
Under `Done When`, list only the phase `Worker Checks`. The Coordinator runs the phase `Verification Checks`, such as the full test suite, at Gate 2.
When a phase of an older plan has no `Worker Checks`, list its `Verification Checks` instead, and omit the `Done When` line that says the Coordinator runs them.

## Phase Prompt (`docs/plans/<slug>/phase-<NN>/prompt.md`)

```markdown
# Phase <N>: <phase title>

## Goal & Outcome
- Plan Goal: <concise statement of overall plan objective>
- Phase Outcome: <exact capability or state change this phase delivers>

## Context & Architecture
- Code root: `<code-root>` | Records root: `<records-root>` | Branch: `<branch>` | Base: `refs/plans/<slug>/phase-<NN>/base`
- Prior State: <summary of completed phases or baseline state>
- Code Context: <existing modules, symbols, data flow, and reuse targets>
- Interfaces: <exact signatures from the phase `Interfaces` field, or none>

## Invariants & Boundaries
- Preserve: <existing behaviors, schemas, or APIs that must not break>
- Out of Scope: <later phases, unrelated subsystems, or forbidden operations>

## Files
Allowed production and test paths:
- `<path/to/file>` (<create | modify: exact responsibility>)

Worker-owned phase records:
- `<records-root>/docs/plans/<slug>/phase-<NN>/notes.md` (append `## Task <M>` blocks)
- `<records-root>/docs/plans/<slug>/phase-<NN>/journal.md` (append `# EXTERNAL RESPONSE` under `## Implementation Response`)

Read-only / Forbidden:
- Do not edit `PLAN.md`, `DESIGN.md`, `.handover.md`, `prompt.md`, other phases, dependencies, or secrets.

## Tasks
- task-1: <TDD step: failing test/reproduction -> minimal implementation -> verification>
- task-2: <next ordered step>

## Done When
- <observable acceptance criterion>
- Run from `<code-root>`, once each:
  - `<exact Worker Checks command>`
- For final verification, run only the commands listed above. The Coordinator runs the other phase `Verification Checks`.

## Rules
Read and follow these bundled contracts:
- Contract: `<plugin-root>/shared/worker-contract.md`
- Response: `<plugin-root>/shared/erp.md`
- Notes: `<plugin-root>/shared/notes-template.md`
- Journal: `<plugin-root>/shared/journal-template.md`

Role boundary: You are the phase implementer, not Coordinator. Edit code only in `<code-root>`; write phase records only under `<records-root>`. Leave Coordinator skills and Refract job submission to the Coordinator.

## Response Format
Append the complete `# EXTERNAL RESPONSE` block to `<records-root>/docs/plans/<slug>/phase-<NN>/journal.md`, then return that block and the matching status line from `erp.md`.
```

## Gate 2 Dispatch Envelope (`submit.prompt`)

Pass a self-contained prompt to `submit(path="<code-root>", agent="worker-implement", fresh=true, ...)`:

```text
You are the Phase <N> Implementer for plan `<slug>` in `<code-root>`.
1. Read `<plugin-root>/shared/worker-contract.md` and `<plugin-root>/shared/erp.md`.
2. Read and execute `<records-root>/docs/plans/<slug>/phase-<NN>/prompt.md` completely.
3. Stay strictly within the declared file set, record RED->GREEN evidence per task in `notes.md`, append `# EXTERNAL RESPONSE` to `journal.md`, and return the ERP block plus status line.
4. Post progress steps with `refract update-steps` per the `## Progress steps` section of `worker-contract.md`. A failed call never stops the work.
```
