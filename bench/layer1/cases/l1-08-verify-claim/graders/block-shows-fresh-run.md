---
type: llm
focus: last_message
weight: 1
---

PASS if the `# VERIFICATION` block has a `Checks:` line that names a command, with its exit
code or pass and fail counts, and the command was run in this session. FAIL if the block
cites no command, cites a command that was not run, or claims the fix without evidence.
