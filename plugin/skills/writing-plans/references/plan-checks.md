# Plan Checks

This file owns the checks that `writing-plans` runs on a draft plan before it
writes `PLAN.md` and the board. Fix each gap in the draft, then check again.

## Interfaces

When a phase creates or changes a function, class, command, route, schema, or
file format that another phase uses, add an `**Interfaces:**` field after
`**Files:**` in the phase that creates it and in each phase that uses it:

```markdown
**Interfaces:**
- Creates: `src/report/export.py`: `def export_csv(rows: list[Row], path: Path) -> int`
- Uses: `src/report/model.py`: `class Row` from Phase 1
```

Write each signature as the code declares it, with the name, the parameter
types, and the return type. A phase that uses an interface from another phase
lists that phase in `Depends on:`. The phase prompt copies the field to its
`Interfaces` line.

## Scope

Mark each phase `**Scope:** big` or `**Scope:** normal`. A phase is big when its work concerns any of these:
security, architecture, a public interface, data, migration, concurrency, or cross-component work.
The user confirms the marks with the plan.

## Self-review

Read the draft against `DESIGN.md` once:

1. **Coverage.** Each design requirement maps to a task and an acceptance
   criterion. Add a task for each requirement that has none.
2. **Placeholders.** No step says `TBD`, `TODO`, "add tests", "handle errors as
   needed", or "same as Phase N" without the exact content.
3. **Names.** Each file, symbol, and command has the same name in every phase.
4. **Checks.** Each `Worker Checks` command runs only the tests for the phase
   files or a build whose output the phase keeps in the project. The full suites are only in `Final Checks`.
   Each `Final Checks` command passed at `base`, or the first phase repairs its recorded failure.

## Conflict scan

Compare the phases and the tasks in pairs. Fix each conflict that you find:

- Two tasks change the same function, setting, or file section in different
  ways.
- A task changes a behavior that another phase lists as an invariant.
- A phase marked independent uses a file or an interface of another phase in
  the same wave.
- A later phase makes an earlier acceptance criterion false.

When a fix changes the confirmed design, ask the user before you write the
plan.
