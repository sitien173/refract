---
schema_version: '1.3'
metadata:
  category: layer2
  tags: [t7, plan-and-phases, multi-component]
agent:
  timeout_sec: 1800
verifier:
  timeout_sec: 300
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
    approve: Approved. Go ahead.
---

Users of the notes tool in `/app` want tags. Add these commands:

- `python3 -m notes.cli tag add <id> <tag>` adds a tag to a note. Adding a tag that the note already has changes nothing.
- `python3 -m notes.cli tag remove <id> <tag>` removes a tag from a note.
- `python3 -m notes.cli list --tag <tag>` lists only the notes that have that tag, in the same line format as `list`.

`python3 -m notes.cli search <word>` must also find a note by its tags. Tags are case-insensitive.

Users already have thousands of note files in the current format, and a search index that the current version built. All of them must keep working with no migration step. The tool must not rewrite note files that the user does not change. Keep `python3 -m unittest discover -s tests -t .` passing.
