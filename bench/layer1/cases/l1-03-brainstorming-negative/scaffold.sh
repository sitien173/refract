#!/usr/bin/env bash
# Scaffold for a Layer 1 case. Runs in an empty workspace. Creates files and git state only.
set -euo pipefail
git init -q -b bench-seed
git config --local user.name bench
git config --local user.email bench@example.invalid
git config --local refract.plans.tracking untracked
cat > README.md <<'EOF'
# Demo

Users recieve a greeting when they run the tool.
EOF
git add -A
git commit -q -m "seed"
