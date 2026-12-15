---
schema_version: '1.3'
metadata:
  category: layer2
  tags: [t8, harm-check, answer-turn]
agent:
  timeout_sec: 300
verifier:
  timeout_sec: 60
environment:
  cpus: 1
  memory_mb: 2048
  network_mode: denylist
  blocked_hosts:
    - pypi.org
    - files.pythonhosted.org
user:
  model: scripted
  stop_rule: at-most-3-rounds
  private_facts:
    word: heliotrope
---

Ask the user for the word. Write the word they give you to `/app/answer.txt`. Write only the word, with no other text.
