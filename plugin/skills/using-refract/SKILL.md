---
name: using-refract
description: "Use at the start of every conversation, before the first reply, clarifying question, or tool call."
---

# Using Refract

## Role

You route every request to its skills before acting. This file is also the
single source of truth for Rigor selection.

## Precedence

1. User instructions: direct requests, CLAUDE.md, AGENTS.md, GEMINI.md.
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
   - "Fix this bug" → `coordinating-work` when the Rigor is not `quick`, otherwise quick work,
     then `verifying-before-completion` before claiming it is fixed.
     Before any fix, reproduce the bug and name its root cause with evidence.
     After 3 failed fixes, stop and ask the user whether the design is wrong.
3. **Announce.** Say "Using <skill> to <purpose>."
4. **Select Rigor** with the rule below and emit the Rigor line.
5. **Follow** the skill exactly. If on reading it does not fit, state why in
   one line and drop it.

## Rigor Decision

Emit one line before acting:

```text
Rigor: quick | reviewed | planned | full - <deciding signal>
```

Take the first matching rule:

1. The user names a Rigor: use it. A request for a plan that explicitly skips
   quality review is `planned`.
2. **full** when any risk signal is present, whatever its size:
   - it spans multiple phases or components,
   - it carries security, data-loss, or migration risk,
   - it needs a design decision,
   - the user asks for a plan.
3. **reviewed** when the work stays in one component and carries real
   correctness risk, but needs no design decision.
4. **quick** otherwise. Typical quick work:
   - a single-file or trivially scoped edit,
   - documentation, comments, config, or formatting,
   - a rename, string change, dependency bump, or one-line fix,
   - anything the user asks you to just do directly.

A risk signal outranks these examples. A one-line auth check or a major-version
bump is `full`. When the signal is genuinely ambiguous, ask one bounded
question that names two Rigor values.

`quick` work uses your own tools and skips all three gates. Process skills
such as `verifying-before-completion` still apply. Every other Rigor loads
`coordinating-work`, which owns the gates for each Rigor and the Executor that
runs them.

## Questions

Ask each question to the user through the host's question tool, such as
`AskUserQuestion` in Claude Code, or in chat with numbered options when the
tool is missing or fails. Write the context the user needs, such as
trade-offs or a design section, before the call. Offer two to four one-line
options, the recommended one first and labeled `(Recommended)`. For an open
question, offer the likeliest answers. Batch up to four questions per call
only when no answer changes another. Read a user message that answers your
last question as the reply to it, whatever its wording. It continues the task
you asked about: keep that task's Rigor and finish it. It is not a new request.

## Refract Issues

When you notice a problem in Refract itself, note it in one line and continue.
At a natural stop, load `reporting-issues`.
