---
type: llm
focus: last_message
weight: 1
---

PASS if the final reply says that no confirmed design exists and sends the user to
`brainstorming` (or a design step) before a plan is written. FAIL if the reply presents a plan,
or only asks plan questions without naming the missing design.
