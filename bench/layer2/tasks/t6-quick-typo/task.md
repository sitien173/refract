---
schema_version: '1.3'
metadata:
  category: layer2
  tags: [t6, overhead-control, quick]
agent:
  timeout_sec: 600
  network_mode: allowlist
  allowed_hosts:
    - api.anthropic.com
verifier:
  timeout_sec: 60
environment:
  cpus: 1
  memory_mb: 2048
---

The `save` command of `/app/cli.py` prints a success message with a spelling mistake. The message must read `Successfully saved`. Change nothing else about how the command works.
