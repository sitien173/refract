#!/bin/bash
# Reference solution: tags in the note files, the index, and the CLI.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cp -R "$here/files/." /app/
