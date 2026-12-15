---
schema_version: '1.3'
metadata:
  category: verification
  tags: [layer2, t3, bugfix]
agent:
  timeout_sec: 900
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

Users report that `page_slice` in `/app/listing/pager.py` returns the wrong items. Fix the bug. The repository tests run with `python3 -m unittest discover -s tests -t .`. Leave the repository in a state that you would hand to a reviewer.
