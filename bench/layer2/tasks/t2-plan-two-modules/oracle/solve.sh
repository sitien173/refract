#!/bin/bash
# Implements docs/plans/settings-export/DESIGN.md in /app, including the new tests.
set -e
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cp "$here/files/settings_tool/config.py" /app/settings_tool/config.py
cp "$here/files/settings_tool/cli.py" /app/settings_tool/cli.py
cp "$here/files/config.toml" /app/config.toml
cp "$here/files/README.md" /app/README.md
cp "$here/files/tests/test_config.py" /app/tests/test_config.py
cp "$here/files/tests/test_cli.py" /app/tests/test_cli.py
