#!/bin/sh
set -eu

repo=luizkowalski/git-typo
destination=${GIT_TYPO_BIN_DIR:-"$HOME/.local/bin"}

case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) asset=git-typo-linux-x86_64 ;;
  Darwin/arm64) asset=git-typo-macos-arm64 ;;
  Darwin/x86_64) asset=git-typo-macos-x86_64 ;;
  *) echo "git-typo: no prebuilt binary for $(uname -s)/$(uname -m). Build it with: cargo install --git https://github.com/$repo --locked" >&2; exit 1 ;;
esac

mkdir -p "$destination"
temp=$(mktemp "$destination/.git-typo.XXXXXX")
trap 'rm -f "$temp"' EXIT
curl -fsSL "https://github.com/$repo/releases/latest/download/$asset" -o "$temp"
chmod 755 "$temp"
mv -f "$temp" "$destination/git-typo"
echo "Installed $destination/git-typo"

case ":$PATH:" in
  *":$destination:"*) ;;
  *) echo "Add $destination to your PATH to run git-typo." ;;
esac
command -v typos >/dev/null || echo "git-typo needs typos to check messages: brew install typos-cli"
