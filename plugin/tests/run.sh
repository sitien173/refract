#!/usr/bin/env bash

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

"${repo_root}/tests/test-session-start.sh"
"${repo_root}/tests/test-contracts.sh"
node --test "${repo_root}/tests/progress-rows.test.mjs"

if command -v claude >/dev/null 2>&1; then
    claude plugin validate --strict "$repo_root"
    claude plugin test "$repo_root"
elif [[ -n "${CI:-}" ]]; then
    printf 'claude is required in CI\n' >&2
    exit 1
fi
