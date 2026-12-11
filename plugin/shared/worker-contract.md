<!-- refract-shared-version: 4.1.10 -->
# Worker Contract

Execution process for the phase implementer. The phase `prompt.md` lists the
tasks and the paths of the bundled `erp.md`, `notes-template.md`, and
`journal-template.md`. This file defines how to run the tasks.

## Per-task workflow

For each task in order:

1. **Test first.** Write a failing test against existing code or minimal inert
   scaffolding, run it, and confirm it fails on the intended assertion. An
   `ImportError`, `SyntaxError`, or fixture typo is not a behavioral failure.
   Then write the minimal code that passes. For a bug, find the root cause
   before you change code: read the whole error, reproduce the bug, and
   trace the bad value back to its source. The test reproduces the bug, and
   the fix changes that source, not the symptom. For a behavior-preserving
   refactor, keep passing characterization coverage green.
2. **Verify.** Run the targeted tests for this task. Leave the full `Done When`
   commands for the end of the phase. Run a build command only once, after the
   last edit that changes its output.
3. **Record.** Append a `## Task <M>` block to `<plan-dir>/phase-<NN>/notes.md`,
   creating the file from `notes-template.md` when it is missing. Fill every
   sub-section, using `- none` when empty, and record the exact RED and GREEN
   commands and outputs.

## After all tasks

1. Review your own diff against the phase prompt. Check that each task and
   acceptance criterion has a change and a check, that no path is outside the
   allowed paths, that no change goes beyond what a task asks, and that each
   new test checks behavior, not only a mock. Fix each gap that you find.
2. Run each fresh verification command from the phase `Done When` once.
   Do not repeat a passing check, and do not add loops or checks that the
   prompt does not list. Leave the full test suite to the Coordinator unless
   `Done When` lists it.
   A per-task GREEN run of the same command counts when no later edit
   affects it. Otherwise run the command once against the final state.
3. Create `<plan-dir>/phase-<NN>/journal.md` from `journal-template.md` when it
   is missing, and fill its META.
4. Append the `# EXTERNAL RESPONSE` block from `erp.md` under
   `## Implementation Response` in `journal.md`.
5. Return that block and the matching status line from `erp.md`.

On a resumed or `FIX:` batch, append a new batch section to `notes.md` and a
new response block to `journal.md`. Keep earlier notes, responses, and reviews
intact. A `FIX:` batch runs only the checks its prompt lists.

## Scope

- Edit code only in the `<code-root>` named by the prompt, and only the paths
  under `Files` in `prompt.md`, plus `notes.md` and `journal.md`. A `FIX:`
  batch edits only the allowed paths that its prompt lists, plus `notes.md` and
  `journal.md`.
- Write phase records only under `<records-root>`. Outside a wave it equals
  `<code-root>`; in a wave it is the main checkout. If a sandbox means you
  cannot write under `<records-root>`, return `BLOCKED` with that error.
- Treat changes to `.handover.md`, `PLAN.md`, `DESIGN.md`, and `prompt.md` as
  coordinator state. Leave them as they are. List them in `FILES MODIFIED` only
  when you edited them, and do not return `BLOCKED` because of them.
- Leave Git to the coordinator: no commits, resets, stashes, branch changes,
  or ref writes.
- Refer to files by path in the response instead of copying their content, and
  do not write a reference prototype.

## Questions and blockers

For a decision the phase prompt leaves open, run `refract ask "<question>"` and
continue with the answer. Settle routine choices from the plan yourself. The
command reads the injected `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN`
environment variables; keep their values out of all output.

When the command fails or a requirement stays blocked, list the questions under
`CLARIFICATIONS NEEDED`, append the partial response to `journal.md`, and
return it with `NEXT: BLOCKED`.

Stop and return `NEXT: BLOCKED` in the same way when:

- you cannot find the code or context that a task needs,
- a task needs a change to a path or a structure that the prompt does not allow, or
- 3 fixes for the same failure did not work.

Write each item as a question. Give what you tried and the help you need. A
clear question is better than a change that you are not sure of. Before any
`BLOCKED` return, check your diff as in step 1 under After all tasks, and list
each gap in `SUMMARY` without more fixes.

## Progress steps

Report live step progress by piping `{"steps":[{"title":"...","status":"..."}]}`
as UTF-8 JSON on standard input to `refract update-steps`. Run it as a shell
command. Do not call a built-in step, plan, or task tool, because it does not
report to Refract. Valid statuses are
`pending`, `in_progress`, `done`, `skipped`, and `failed`. The command reads
the same injected `REFRACT_ASK_URL` and `REFRACT_ASK_TOKEN` environment
variables; keep their values out of all output.

Post the full list at the start of every run, because each new attempt starts
with no list. A failed `update-steps` call never changes the work and never
causes `BLOCKED`.

1. Call once committed to an ordered list of 3 to 12 distinct steps, aiming for
   3 to 8 steps by grouping small tasks. Skip it for 1 to 2 step tasks, pure
   questions, and open-ended exploration before steps are clear.
2. Send the complete ordered list on every call. When re-planning, splitting,
   or adding steps, place each step at its execution position rather than
   appending it at the end.
3. Mark the active step `in_progress`. Mark multiple steps `in_progress` when
   running work concurrently, such as parallel subagents.
4. Call it in parallel with the first tool call of a step so it adds no extra
   turn. Call it at the start with the first step `in_progress`, then on each
   transition with the finished step `done` and the next step `in_progress`.
5. Whenever a step changes to `done`, state in 1 to 2 sentences what completed
   and what comes next in the same message.
6. After the final step finishes, call it one last time with all steps set to
   `done` before the final reply.
7. Title: short imperative title of 2 to 6 words in plain user terms, such as
   Merge branch into main. No plan numbers, IDs, labels like 0.1, Step 2:, P0,
   or code identifiers unless the user named them.
