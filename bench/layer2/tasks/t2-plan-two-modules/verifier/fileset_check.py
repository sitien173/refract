"""Check that only the design file set differs between the submission and the verifier seed copy.

Usage: fileset_check.py SEED REPO ALLOWED...
Walks both trees without Git. Skips the root `.git` directory, `docs/plans/`, `__pycache__/`, and
`*.pyc`. Exits 0 only when every path outside ALLOWED has the same type, the same content, and the
same executable bit in both trees. A directory that cannot be read fails the check.
"""

import os
import sys


def fail(error):
    raise error


def entries(root):
    found = {}
    for here, dirs, files in os.walk(root, onerror=fail):
        rel = os.path.relpath(here, root)
        rel = "" if rel == "." else rel
        for name in list(dirs):
            path = os.path.join(rel, name)
            if path in (".git", os.path.join("docs", "plans")) or name == "__pycache__":
                dirs.remove(name)
            elif os.path.islink(os.path.join(root, path)):
                dirs.remove(name)
                found[path] = ("link", os.readlink(os.path.join(root, path)))
        for name in files:
            path = os.path.join(rel, name)
            full = os.path.join(root, path)
            if name.endswith(".pyc"):
                continue
            if os.path.islink(full):
                found[path] = ("link", os.readlink(full))
            elif os.path.isfile(full):
                with open(full, "rb") as handle:
                    found[path] = ("file", handle.read(), os.stat(full).st_mode & 0o111 != 0)
            else:
                found[path] = ("other", b"")
    return found


def main(seed, repo, allowed):
    before, after = entries(seed), entries(repo)
    bad = sorted(p for p in before.keys() | after.keys() if before.get(p) != after.get(p))
    outside = [p for p in bad if p not in allowed]
    for path in outside:
        print(f"file outside the design file set changed: {path}", file=sys.stderr)
    return 1 if outside else 0


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit("usage: fileset_check.py SEED REPO ALLOWED...")
    sys.exit(main(sys.argv[1], sys.argv[2], set(sys.argv[3:])))
