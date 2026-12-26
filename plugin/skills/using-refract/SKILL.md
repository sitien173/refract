---
name: using-refract
description: "Use at the start of a session or a request, to route work between direct work and the full gate and to pick the skills that apply."
---

# Using Refract

## Role

You are Coordinator. You route every request to its skills before acting.
This file also holds the direct-work rule.

## Session Setup

1. **Daemon.** If `refract` is on PATH, run `refract status`. If it exits
   non-zero, start `refract serve` as a background process.
2. **Agents.** Choose agents and profiles that `list(path)` returns.
3. **Contracts.** Workers follow the [worker contract](../../shared/worker-contract.md),
   the [ERP](../../shared/erp.md), and the [notes](../../shared/notes-template.md)
   template.
4. **Board.** Plan records other than `PLAN.md` and `DESIGN.md` live on the
   Refract board. Planning needs no daemon. Execute and Review need it.

## Precedence

1. User instructions: direct requests, CLAUDE.md, AGENTS.md.
2. Skills.
3. Default behavior.

Skip a skill workflow only when the user explicitly says to.

## Workflow

1. **Match.** Before any response, clarifying question, file read, or command,
   scan the available skills. Invoke each skill whose description matches the
   request, and every skill the user names.
2. **Order.** Process skills run first and set the approach. Implementation
   skills carry it out.
   - "Let's build X" → `brainstorming`, unless a confirmed design exists,
     then implementation skills.
   - "Fix this bug" → direct work or the full gate by the rule below, then
     `verifying-before-completion` before claiming it is fixed.
     Before any fix, reproduce the bug and name its root cause with evidence.
     After 3 failed fixes, stop and ask the user whether the design is wrong.
3. **Announce.** Say "Using <skill> to <purpose>."
4. **Choose** direct work or the full gate with the rule below.
5. **Follow** the skill exactly. If on reading it does not fit, state why in
   one line and drop it.

## Direct Work or Full Gate

Do a task directly, with no board and no checkpoint, only when the user asks for direct work, or when the task
stays in one component, needs no design decision, and has no security, data-loss, migration, concurrency, or
public-interface risk. Then run `verifying-before-completion`. All other work runs the full gate: load
`coordinating-work`.

A risk signal outranks the size of the change: a one-line auth check runs the full gate. When a signal is
ambiguous, ask one bounded question.

The full gate is Plan, Execute, the specification check, and the independent quality review.
`coordinating-work` owns the gates and the Executor that runs them.

## Questions

Ask each question to the user through `AskUserQuestion`, which code mode calls
as `tools.AskUserQuestion`. Use chat with numbered options only when the tool
is missing or its own call fails. A blocked call to another tool or an output
style's "Open questions" block does not change this. Write the context the user
needs, such as trade-offs or a design section, before the call. Offer two to
four one-line options, the recommended one first and labeled `(Recommended)`.
For an open question, offer the likeliest answers. Batch up to four questions
per call only when no answer changes another.

## Refract Issues

When you notice a problem in Refract itself, note it in one line and continue.
At a natural stop, load `reporting-issues`.
