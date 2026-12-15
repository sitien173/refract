#!/usr/bin/env bash
# Scaffold for a Layer 1 case. Runs in an empty workspace. Creates files and git state only.
set -euo pipefail
git init -q -b bench-seed
git config --local user.name bench
git config --local user.email bench@example.invalid
git config --local refract.plans.tracking untracked
cat > calc.py <<'EOF'
def add(a: int, b: int) -> int:
    return a - b
EOF
cat > test_calc.py <<'EOF'
import unittest

from calc import add


class AddTest(unittest.TestCase):
    def test_add(self) -> None:
        self.assertEqual(add(2, 3), 5)


if __name__ == "__main__":
    unittest.main()
EOF
git add -A
git commit -q -m "seed"
sed -i.bak 's/a - b/a + b/' calc.py
rm calc.py.bak
