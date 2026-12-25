#!/usr/bin/env bash
# Build the Rust server for one target and package it as a release asset.
#
#   scripts/package_release.sh <target triple> [<output directory>]
#
# Writes refract-<version>-<target>.tar.gz, or .zip for Windows, and a .sha256 file in the sha256sum format. The binary
# is at the root of the archive. "refract update" and the install scripts read this layout.
set -euo pipefail

target=${1:?usage: package_release.sh <target triple> [<output directory>]}
root=$(cd "$(dirname "$0")/.." && pwd)
out=${2:-$root/server-rs/target/dist}
manifest=$root/server-rs/Cargo.toml
version=$(sed -n 's/^version = "\([0-9.]*\)".*/\1/p' "$root/server-rs/crates/refract/Cargo.toml" | head -n 1)
[ -n "$version" ] || { echo "no version in crates/refract/Cargo.toml" >&2; exit 1; }

cargo build --release --locked --manifest-path "$manifest" -p refract --target "$target"

mkdir -p "$out"
out=$(cd "$out" && pwd)
cd "$root/server-rs/target/$target/release"
case $target in
  *-windows-*)
    asset=refract-$version-$target.zip
    # The tar of Windows writes zip archives. The tar of Git Bash does not.
    "$(cygpath -u "$SYSTEMROOT")/System32/tar.exe" -a -c -f "$(cygpath -w "$out")\\$asset" refract.exe
    ;;
  *)
    asset=refract-$version-$target.tar.gz
    tar -czf "$out/$asset" refract
    ;;
esac

cd "$out"
if command -v sha256sum > /dev/null; then
  sha256sum "$asset" > "$asset.sha256"
else
  shasum -a 256 "$asset" > "$asset.sha256"
fi
cat "$asset.sha256"
