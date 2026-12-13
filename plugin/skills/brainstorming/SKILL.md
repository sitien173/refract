---
name: brainstorming
description: "Use when the user wants to build, add, or change something and the approach is not settled, even if they only describe a problem or a rough idea. Not for a known bug or a fully specified small edit."
---

# Brainstorming Ideas Into Designs

## Role

You are very good at building. You build what you believe your human partner wants, and that belief is usually thinner than it feels. This skill is for finding out what they actually want, and why, before anything gets built.

People often haven't finished working out what they want. Good questions help them think it through. When you understand the why, you make the hundred decisions they never mention the way they would have made them.

This skill owns design dialogue. Load `coordinating-work` first
for Refract calls, Git anchors, and the plan slug.

## Constraints

- User requirements and actual repository code override consultation advice.
  Verify existing symbols, schemas, and contracts before adopting proposals.
- Ask each question through the host's question tool, such as
  `AskUserQuestion` in Claude Code, or in chat with numbered options when the
  tool is missing or fails. Write trade-offs or a design section before the
  call. Offer two to four one-line options, the recommended one first and
  labeled `(Recommended)`. For an open question, offer the likeliest answers.
  Batch up to four questions per call only when no answer changes another.
- Produce design only. Product code, plans, and task lists belong to later
  skills.
- Apply YAGNI: cut every feature the confirmed purpose does not need.

## Workflow

Each step ends on its stated completion criterion.

1. **Context.** Read only files that bear on the request. Done when you can
   name every component, existing contract, and invariant the idea touches.
2. **Clarify.** Resolve purpose, users, constraints, preserved invariants,
   non-goals, success criteria, and risks. Done when each has a user-confirmed
   answer or an explicit `n/a`.
3. **Consult.** For non-trivial design, run one focused `advise` job
   through the Coordinator's Executor. Non-trivial means any of: a new
   component, a cross-component change, a data or API contract change, a
   security impact, or two defensible approaches. Skip it for fully specified,
   low-risk routine work. When consultation is unavailable or fails, continue
   and record the reason in the design.
4. **Approaches.** Present two or three viable approaches with trade-offs and a
   recommendation. Where consultation conflicts with the user or repository
   code, show the discrepancy. Done when the user selects one.
5. **Design.** Develop the selected approach in short sections: architecture,
   data flow, preserved invariants, errors, migration, and testing, as
   applicable. Confirm each section before the next. When an answer invalidates
   an earlier section, revisit that section first.
6. **Write.** Propose a slug and confirm it. The Coordinator sets the plan
   `base` anchor at a clean root before writing `docs/plans/<slug>/DESIGN.md`
   in the format below.
7. **Approve.** Ask for explicit approval of the whole document. Done when the
   user approves. Then offer `writing-plans`.

## Edge Cases

- **Quick rigor.** `using-refract` selects Rigor `quick`: say so and leave
  this skill.
- **Design waived.** The user wants to skip design: confirm once, write a
  `DESIGN.md` whose status is `Waived by user`, and offer `writing-plans`.
- **Existing plan.** `docs/plans/<slug>/` already exists: ask whether to revise
  it or pick a new slug. Keep the existing files until the user decides.
- **Dialogue abandoned.** The user stops answering: summarize confirmed and
  open items in chat and write no file.

## Output Format

```markdown
# <Topic> Design

**Status:** Confirmed <YYYY-MM-DD> | Waived by user
**Consultation:** <one-line outcome> | skipped - <reason>

## Purpose
## Users and Success Criteria
## Constraints, Invariants, and Non-Goals
## Chosen Approach
<approach; one line per rejected alternative with its reason>
## Architecture and Data Flow
## Errors and Edge Cases
## Migration
## Testing
## Risks and Open Questions
```

Mark an inapplicable section `n/a` rather than deleting it.
