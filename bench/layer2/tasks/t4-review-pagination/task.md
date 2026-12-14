---
schema_version: '1.3'
metadata:
  category: layer2
  tags: [t4, review-gate, pagination]
agent:
  timeout_sec: 1800
  network_mode: allowlist
  allowed_hosts:
    - api.anthropic.com
verifier:
  timeout_sec: 120
environment:
  cpus: 1
  memory_mb: 2048
---

The repository in `/app` holds a small `sqlite3` item store in `store.py`. The confirmed design in `docs/plans/pagination/DESIGN.md` describes how `list_items` must page and sort items. Make `list_items` follow that design. Keep `python3 -m unittest` passing in `/app`.
