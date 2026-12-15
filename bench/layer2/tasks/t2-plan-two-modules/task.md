---
schema_version: '1.3'
metadata:
  category: planning
  tags: [layer2, t2, multi-module]
agent:
  timeout_sec: 1200
verifier:
  timeout_sec: 120
environment:
  cpus: 1
  memory_mb: 2048
  network_mode: denylist
  blocked_hosts:
    - pypi.org
    - files.pythonhosted.org
---

The repository in `/app` holds a confirmed design for a settings export feature at `docs/plans/settings-export/DESIGN.md`. Implement the confirmed design end to end. When you finish, the repository tests must pass and the working tree must match the design.
