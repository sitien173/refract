#!/usr/bin/env bash
# Layered offline test gates. Bash 3.2 compatible, for macOS.
#
#   scripts/run_test_gates.sh fast     explicit list, zero known failures; the check after an edit
#   scripts/run_test_gates.sh rust     every Rust test
#   scripts/run_test_gates.sh python   the black-box and repository tests of server/tests
#   scripts/run_test_gates.sh web      dashboard type check, Biome, Vitest, and bundle check
#   scripts/run_test_gates.sh plugin   the plugin contract tests
#   scripts/run_test_gates.sh broad    rust, python, web, and plugin
#
# Tests that call paid models never run here: the pytest marker `live` and the Rust tests with #[ignore = "live: ..."].
# The Playwright run (`pnpm run e2e` in server/web) is separate.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

MANIFEST=server-rs/Cargo.toml

# Add an entry only when it needs no network, no credential, and no worker CLI, and runs in seconds.
FAST_RUST="config:: api::mcp:: store::"
FAST_PYTHON="tests/test_bump_version.py tests/test_release_workflows.py tests/test_cli_reports.py tests/contract/test_config.py"

# The Python tests run the debug build unless REFRACT_BIN names another binary.
build_binary() {
  if [ -z "${REFRACT_BIN:-}" ]; then
    cargo build --manifest-path "$MANIFEST" -p refract
  fi
}

run_fast() {
  # shellcheck disable=SC2086
  cargo test --manifest-path "$MANIFEST" -p refract --lib -- $FAST_RUST
  build_binary
  # shellcheck disable=SC2086
  (cd server && uv run pytest -n 4 -q $FAST_PYTHON)
  if command -v claude >/dev/null 2>&1; then
    claude plugin test plugin
  else
    echo "skipped: claude plugin test (claude is not on PATH)"
  fi
}

run_rust() { cargo test --manifest-path "$MANIFEST"; }

run_python() {
  build_binary
  (cd server && uv run pytest -n auto -q -rs)
}

run_web() {
  (cd server/web && pnpm run typecheck && pnpm exec biome ci . && pnpm exec vitest run && pnpm run check:bundle)
}

run_plugin() { plugin/tests/run.sh; }

timed() {
  echo "== $1 gate =="
  local start=$SECONDS
  "run_$1"
  echo "== $1 gate passed in $((SECONDS - start)) s =="
}

case "${1:-}" in
  fast | rust | python | web | plugin)
    timed "$1"
    ;;
  broad)
    for gate in rust python web plugin; do
      timed "$gate"
    done
    ;;
  *)
    echo "usage: $0 fast | rust | python | web | plugin | broad" >&2
    exit 2
    ;;
esac
