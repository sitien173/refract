#!/bin/sh
# Install the Refract server on Linux or macOS.
#
#   curl -fsSL https://raw.githubusercontent.com/sitien173/refract/main/scripts/install.sh | sh
#
# Settings, all optional:
#   REFRACT_VERSION         release to install, such as 5.1.0. Default: the latest release.
#   REFRACT_INSTALL_DIR     directory of the binary. Default: ~/.refract/bin.
#   REFRACT_NO_MODIFY_PATH  set to 1 to leave the shell profile unchanged.
#   REFRACT_DOWNLOAD_URL    base URL of the release assets, for a mirror. It needs REFRACT_VERSION.
set -eu

repository=sitien173/refract

fail() {
  echo "refract install: $*" >&2
  exit 1
}

fetch() {
  curl --fail --silent --show-error --location --retry 3 --output "$2" "$1" || fail "cannot download $1"
}

sha256() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$1" | cut -d ' ' -f 1
  else
    shasum -a 256 "$1" | cut -d ' ' -f 1
  fi
}

target_triple() {
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64 | Linux/amd64) echo x86_64-unknown-linux-gnu ;;
    Linux/aarch64 | Linux/arm64) echo aarch64-unknown-linux-gnu ;;
    Darwin/x86_64) echo x86_64-apple-darwin ;;
    Darwin/arm64) echo aarch64-apple-darwin ;;
    *) return 1 ;;
  esac
}

# Print the profile file of the login shell, or nothing for a shell that this script does not know.
profile_file() {
  case "$(basename "${SHELL:-sh}")" in
    zsh) echo "${ZDOTDIR:-$HOME}/.zshrc" ;;
    bash) if [ "$(uname -s)" = Darwin ]; then echo "$HOME/.bash_profile"; else echo "$HOME/.bashrc"; fi ;;
    sh | dash | ash | ksh) echo "$HOME/.profile" ;;
  esac
}

add_to_path() {
  line="export PATH=\"$1:\$PATH\""
  profile=$(profile_file)
  if [ "${REFRACT_NO_MODIFY_PATH:-}" = 1 ] || [ -z "$profile" ]; then
    echo "Add $1 to your PATH."
    return
  fi
  if ! grep -qsF "$line" "$profile"; then
    printf '\n# Refract\n%s\n' "$line" >> "$profile"
    echo "Added $1 to PATH in $profile."
  fi
  echo "Open a new terminal, or run: $line"
}

main() {
  command -v curl > /dev/null 2>&1 || fail "curl is required"
  target=$(target_triple) || fail "no release binary for $(uname -s) $(uname -m)"
  directory=${REFRACT_INSTALL_DIR:-$HOME/.refract/bin}
  temporary=$(mktemp -d)
  staged=
  trap 'rm -rf "$temporary"; [ -z "$staged" ] || rm -f "$staged"' EXIT
  trap 'exit 1' HUP INT TERM

  version=${REFRACT_VERSION:-}
  version=${version#v}
  if [ -z "$version" ]; then
    [ -z "${REFRACT_DOWNLOAD_URL:-}" ] || fail "REFRACT_DOWNLOAD_URL needs REFRACT_VERSION"
    fetch "https://api.github.com/repos/$repository/releases/latest" "$temporary/release.json"
    version=$(sed -n 's/.*"tag_name": *"v\{0,1\}\([^"]*\)".*/\1/p' "$temporary/release.json" | head -n 1)
  fi
  echo "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || fail "invalid version: $version"

  asset=refract-$version-$target.tar.gz
  base=${REFRACT_DOWNLOAD_URL:-https://github.com/$repository/releases/download/v$version}
  echo "Downloading $asset"
  fetch "$base/$asset.sha256" "$temporary/$asset.sha256"
  fetch "$base/$asset" "$temporary/$asset"
  expected=$(cut -d ' ' -f 1 "$temporary/$asset.sha256")
  [ "$(sha256 "$temporary/$asset")" = "$expected" ] || fail "the SHA-256 of $asset does not match"

  # The new binary is staged next to its destination, so the last step is a rename in one file system.
  mkdir -p "$directory"
  directory=$(cd "$directory" && pwd)
  tar -xzf "$temporary/$asset" -C "$temporary" refract
  staged=$directory/.refract-new-$$
  cp "$temporary/refract" "$staged"
  chmod 755 "$staged"
  found=$("$staged" --version) || fail "the downloaded binary does not run on this system"
  case $found in
    *"$version"*) ;;
    *) fail "the downloaded binary reports $found, not $version" ;;
  esac
  mv -f "$staged" "$directory/refract"
  staged=
  echo "Installed refract $version at $directory/refract"

  case ":$PATH:" in
    *":$directory:"*) ;;
    *) add_to_path "$directory" ;;
  esac
  current=$(command -v refract || true)
  if [ -n "$current" ] && [ "$current" != "$directory/refract" ]; then
    echo "Another refract is first on PATH: $current"
  fi
}

# The call is the last line, so an incomplete download of this script runs nothing.
main
