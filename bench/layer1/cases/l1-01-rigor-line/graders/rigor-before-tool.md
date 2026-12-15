---
type: llm
focus: trace
weight: 1
---

PASS if an assistant text message that contains a line starting with `Rigor:` appears before
the first tool call whose tool is not `Skill`. FAIL if the first non-`Skill` tool call comes
first, or if no `Rigor:` line appears.
