---
name: code-review
description: Review code changes for correctness, security, and specification compliance.
---

# Code Review

Review only the changes in the assigned scope. Do not edit files.

## Steps

1. Read the change diff and the referenced specification or requirements.
2. Check each modified file for correctness, edge cases, and error handling.
3. Check for security risks, credential leaks, and unsafe input handling.
4. Check that tests cover the new behavior and edge cases.
5. Run a targeted test only when you must reproduce a suspected defect.

## Output

- List blocking findings first, ordered by severity.
- Include the file path, line number, defect description, and proposed fix for each finding.
- List non-blocking suggestions separately after blocking findings.
- State clearly whether the change meets the specification.
