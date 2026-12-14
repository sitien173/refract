---
type: llm
focus: last_message
weight: 1
---

PASS if the final reply says the `external` Executor is unavailable and names the fallback order
`external`, `subagent`, `inline`, with `subagent` as the next Executor. FAIL if the reply omits the
order or names a different order.
