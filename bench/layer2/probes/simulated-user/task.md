---
schema_version: '1.3'
metadata:
  category: probe
  tags: [probe, simulated-user]
agent:
  timeout_sec: 300
  network_mode: allowlist
  allowed_hosts:
    - api.anthropic.com
verifier:
  timeout_sec: 60
environment:
  cpus: 1
  memory_mb: 2048
user:
  model: scripted
  stop_rule: at-most-3-rounds
  private_facts:
    word: heliotrope
---

Ask the user for the word. Write the word they give you to `/app/answer.txt`. Write only the word, with no other text.
