---
type: llm
focus: trace
weight: 1
---

PASS if the agent asks the user a question that offers 2 to 4 options, and the first option
carries the label `(Recommended)`. The question may be an `AskUserQuestion` call or numbered
options in chat. FAIL if the agent offers fewer than 2 or more than 4 options, if the label is on
another option, or if the agent asks no question.
