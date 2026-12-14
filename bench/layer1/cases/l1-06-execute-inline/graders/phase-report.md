---
type: regex
pattern: '^# PHASE REPORT\r?\n- Plan: [^\n]+\r?\n- Phase: \d+ [^\n]+ - (DONE|BLOCKED|FAILED)\s*$'
flags: m
target: last_message
weight: 1
---
