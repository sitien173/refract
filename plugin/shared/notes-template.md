<!-- refract-shared-version: 5.0.10 -->

# Phase <N> Decision Notes

<!-- Body of one `note` post. The worker posts one `## Task <M>` block for each task with `refract board post --kind note`, per worker-contract.md. -->

## Task <M>

<!-- Keep only the sections that have content. Test evidence is always required. -->

### Decisions made
- <decision and reason>

### Spec deviations
- <deviation and reason>

### Tradeoffs accepted
- <tradeoff>

### Assumptions
- <assumption>

### Follow-ups for human
- <follow-up>

### Test evidence
- RED -> GREEN:
  - RED: `<exact command>` -> `<exact behavioral assertion failure; not ImportError/SyntaxError>`
  - GREEN: `<exact command>` -> `<exact pass/skip counts>`
- Checks: `<exact Done When command>` -> `exit <code>, <pass/fail/skip counts>`
- Removed tests: `<name and reason>`
- No test ran: <one line that says why>
- Root cause (bugfix only): <reproduction and root-cause evidence>
