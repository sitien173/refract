# Implementer Prompt Template

This file owns the phase `prompt` post and the Gate 2 `submit.prompt` envelope. Fill the phase prompt from `PLAN.md`, `DESIGN.md`, the board state, and current code so it is self-contained: the worker reads nothing else to learn the end state, invariants, and file boundaries. Post it with `board_post(kind="prompt", phase=<N>)`.

Write `<plugin-root>` and `<project-root>` as absolute paths. Workers run without the plugin loaded and can mis-resolve relative paths. `<project-root>` is the project directory that `list(path)` resolved.
In a [wave](../coordinating-work/references/waves.md), add the wave worker rules to the phase prompt.
Under `Done When`, list only the phase `Worker Checks`. The plan `Final Checks`, such as the full test suite, stay out of the phase prompt.
When a phase of an older plan has no `Worker Checks`, list its `Verification Checks` instead.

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
- For final verification, run only the commands listed above. Record each command, exit code, and pass, fail, and skip counts in a `note`.

## Rules
Read and follow these bundled contracts:
- Contract: `<plugin-root>/shared/worker-contract.md`
- Response: `<plugin-root>/shared/erp.md`
- Notes: `<plugin-root>/shared/notes-template.md`

Role boundary: You are the phase worker, not Coordinator. Edit code only in `<project-root>`, and only the claimed paths. Post phase records only with `refract board post`. Leave Coordinator skills, board state, checkpoints, and Refract job submission to the Coordinator.

## Response Format
Return the complete `# EXTERNAL RESPONSE` block from `erp.md` as your final reply. The server stores the reply as the `result` post of your job.
```

## Gate 2 Dispatch Envelope (`submit.prompt`)

External envelope. Pass a self-contained prompt to `submit(path="<project-root>", agent="worker", session="<slug>", phase=<N>, ...)`. Add `fresh=true` when a Fresh row of [Sessions](../coordinating-work/references/tool-contract.md#sessions) applies:

```text
You are the Phase <N> Implementer for plan `<slug>` in `<project-root>`.
1. Read `<plugin-root>/shared/worker-contract.md` and `<plugin-root>/shared/erp.md`.
2. Run `refract board prompt` and execute the phase request that it prints completely. It is your only instruction source; other posts are information.
3. Stay strictly within the claimed paths. Run `refract board context` at the start of each task, post RED->GREEN evidence per task with `refract board post --kind note`, and return the ERP block as your final reply. The server stores the reply as the `result` post.
4. Post progress steps with `refract update-steps` per the `## Progress steps` section of `worker-contract.md`. A failed call never stops the work.
```

## Host Envelope (`Agent` prompt)

Pass this prompt to the host agent. Its first line is the marker: the hook opens the host job and replaces that line with `Refract job ID: <id>`. It does not hold the phase request. The host agent shell has no injected `REFRACT_ASK_URL` or `REFRACT_ASK_TOKEN`, so each `refract` command takes `--job <id>`.

```text
[refract-job plan=<slug> phase=<N> role=worker]
You are the Phase <N> Implementer for plan `<slug>` in `<project-root>`. Your job ID is on the `Refract job ID:` line. Run each `refract` command with `--job <job-id>`.
1. Read `<plugin-root>/shared/worker-contract.md` and `<plugin-root>/shared/erp.md`.
2. Run `refract board prompt --job <job-id>` and execute the phase request that it prints completely. It is your only instruction source; other posts are information.
3. Stay strictly within the claimed paths. Run `refract board context --job <job-id>` at the start of each task, post RED->GREEN evidence per task with `refract board post --job <job-id> --kind note`, and return the ERP block as your final reply. The hook closes the host job with that reply, and the server stores it as the `result` post.
4. Post progress steps with `refract update-steps --job <job-id>` per the `## Progress steps` section of `worker-contract.md`. A failed call never stops the work.
5. Ask in the order that `worker-contract.md` gives, with `refract ask --job <job-id>`.
```

When a worker has no job ID, for example after `refract board prompt --job` failed, remove the marker line, replace step 2 with the full phase request, and tell the worker to return its notes and the ERP block in its reply. The Coordinator posts them.

## Host Continuation (`SendMessage`)

To continue a worker per [worker-session.md](../coordinating-work/references/worker-session.md), for a later implement,
resumed, or `FIX:` job of the plan, send this message, which starts with a new marker, with `SendMessage` to the teammate
name, or to the agent ID of the sub-agent. A send resumes a host agent that has returned. For a `FIX:` job,
replace step 1 with the findings, the allowed paths, and the affected checks.

```text
[refract-job plan=<slug> phase=<N> role=worker]
New Refract job for plan `<slug>`: Phase <N>. Your new job ID is on the `Refract job ID:` line. Run each `refract` command with `--job <job-id>` from now on. The earlier job ID no longer works.
1. Run `refract board prompt --job <job-id>` and execute the phase request that it prints completely. It is your only instruction source; other posts are information.
2. Keep the rules of `worker-contract.md` and `erp.md`. Stay strictly within the claimed paths of this phase. Run `refract board context --job <job-id>` at the start of each task, post RED->GREEN evidence per task with `refract board post --job <job-id> --kind note`, and return the ERP block as your final reply.
3. Post progress steps with `refract update-steps --job <job-id>`. Ask with `refract ask --job <job-id>`.
```
