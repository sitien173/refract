---
name: writing-plans
description: "Use when a confirmed design needs an implementation plan, or the user asks to break agreed work into phases. Without a confirmed design, use brainstorming first."
---

# Writing Plans

## Role

This skill owns plan structure. Load `coordinating-work` first.

## Constraints

- Do not call `list` or `submit` while authoring.
- Do not hard-code a default profile, target, model, or provider. Record a
  profile only when the user pins one.
- Every path, criterion, and command is exact and checkable. Each `Verification Checks` command must exist today and pass
  at the plan `base`. When one fails, the first phase repairs the baseline; otherwise every later evidence gate proves nothing.
  `Worker Checks` have no plan baseline, because they can name files that the phase creates.

## Workflow

1. **Resume check.** List the boards with `board_read(path)`. A board for the same topic whose status is not `DONE` is
   active work to keep: stop and offer `executing-plans`, `executing-plans-autonomously`, or a new slug.
2. **Inputs.** Require a confirmed `DESIGN.md`; without one, offer
   `brainstorming` and stop.
3. **Scope & Baseline.** Read `DESIGN.md` and only enough code to name exact files and reuse targets. Send `refract:scout` for a wide search.
   Run the verification commands on the current files, which become the plan `base`, and record their baseline results.
4. **Phase.** Divide work into outcome-based phases of two to four related
   tasks that one implementation job can safely own; smaller work is one phase.
5. **Depend.** A missing `Depends on:` line means the phase depends on the previous phase. Mark phases independent
   only when their `Files:` lists are disjoint and neither needs an API, schema, or fixture the other creates. Shared files such as
   lockfiles or `CHANGELOG.md` force a dependency. Reject cycles and unknown phase numbers.
6. **Detail.** Fill the plan header and phase template below. Done when each phase
   has exact files, preserved invariants, observable criteria, reviewer checks, worker checks, and verification checks,
   and the draft passes [plan-checks.md](references/plan-checks.md).
7. **Commit.** Specify one Conventional Commit message for the completed plan, or `none`.
   The optional end commit is the only Git write of a plan. Add `**Parallel:** workspaces` only when the user asks
   for it and the Executor is `external`: each phase then runs in its own [workspace](../coordinating-work/references/workspaces.md).
8. **Write.** Create `PLAN.md`. Create the board with `board_write op=create`, one phase for each plan phase
   with its `Files` and `Depends on`, and write the [initial values](../coordinating-work/references/board.md#initial-values),
   with the state key `parallel` set to `workspaces` when the header says so.
   In a Git project, record the paths that `git status --porcelain` lists in `base_dirty`.
   Capture the plan `base` checkpoint. Without the daemon, write `PLAN.md` only and tell the user "Start `refract serve`".
9. **Follow up.** Never start execution with an implicit default. Ask the Executor, quality review gate, worker
   session, and next-step questions per [follow-up.md](references/follow-up.md), then load the chosen skill.

## Storage

Every executable plan uses `docs/plans/<slug>/` holding `PLAN.md` and `DESIGN.md`. Every other plan record lives on the
Refract board. `PLAN.md` is the source of the phase definitions, and the board mirrors them: after a phase change in
`PLAN.md`, update it with `board_write op=phase`. A documentation-only plan may use `docs/plans/<slug>-plan.md`;
convert it to folder layout before execution.

## Plan and Phase Template

```markdown
# <Topic> Plan

**Design:** [DESIGN.md](DESIGN.md)
**Context key:** `<slug>`
**Commit:** `type(scope): concise plan outcome` | `none`
**Parallel:** workspaces (optional; omit for wave mode)

## Outcome & Scope
<overall goal, preserved invariants, and out-of-scope boundaries>

## Baseline Evidence
- `<exact command>`: <pass/skip counts at plan base>

### Phase N: <outcome>

**Phase Request:** <complete phase request and distinct use cases>
**Goal:** <one outcome>
**Depends on:** <Phase N, Phase M | none>
**Invariants & Boundaries:** <what to preserve; what is out of scope>
**Files:**
- Modify: `path/to/file`
- Create: `path/to/file`
**Tasks:**
1. <related TDD task>
**Acceptance Criteria:**
- <observable criterion>
**Reviewer Checklist:**
- <risk or requirement to inspect>
**Worker Checks:**
- `<exact command for the tests of the phase files, or a build whose output the phase keeps in the project>`
**Verification Checks:**
- `<exact command, including the full test suite>`
```
