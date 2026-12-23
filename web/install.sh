#!/bin/sh
# IronFarm installer for Linux and macOS, served by the farm at /install.sh.
#
#   curl -fsSL {{server}}/install.sh | sh -s -- join <key>
#
# Downloads the newest IronFarm from GitHub (checking its SHA-256), puts it in
# ~/.local/bin (or /usr/local/bin when run as root), then, given "join <key>",
# joins this farm and starts IronFarm with the computer. Options of `ironfarm
# join` may follow the key, e.g. --remote-limits.
set -eu

SERVER="{{server}}"
REPO="ahutlet/ironfarm"

os=$(uname -s)
arch=$(uname -m)
case "$os-$arch" in
  Linux-x86_64 | Linux-amd64) asset=ironfarm-linux-x86_64 ;;
  Linux-aarch64 | Linux-arm64) asset=ironfarm-linux-arm64 ;;
  Darwin-arm64) asset=ironfarm-macos-arm64 ;;
  Darwin-x86_64) asset=ironfarm-macos-x86_64 ;;
  *) echo "IronFarm has no build for $os on $arch." >&2; exit 1 ;;
esac

if [ "$(id -u)" = 0 ]; then dir=/usr/local/bin; else dir="$HOME/.local/bin"; fi
mkdir -p "$dir"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

base="https://github.com/$REPO/releases/latest/download"
echo "Downloading $asset ..."
curl -fsSL -o "$tmp/ironfarm" "$base/$asset"
curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS"
want=$(awk -v a="$asset" '$2 == a || $2 == "*" a { print $1 }' "$tmp/SHA256SUMS")
if command -v sha256sum >/dev/null 2>&1; then got=$(sha256sum "$tmp/ironfarm" | cut -d' ' -f1)
else got=$(shasum -a 256 "$tmp/ironfarm" | cut -d' ' -f1); fi
if [ -z "$want" ] || [ "$want" != "$got" ]; then
  echo "The download's checksum does not match the release; not installing it." >&2
  exit 1
fi
chmod 755 "$tmp/ironfarm"
[ "$os" = Darwin ] && xattr -d com.apple.quarantine "$tmp/ironfarm" 2>/dev/null || true
mv "$tmp/ironfarm" "$dir/ironfarm"
echo "Installed $("$dir/ironfarm" --version) in $dir"
case ":$PATH:" in *":$dir:"*) ;; *) echo "Add $dir to your PATH to run 'ironfarm' by name." ;; esac

if [ "${1:-}" = join ] && [ -n "${2:-}" ]; then
  key=$2
  shift 2
  "$dir/ironfarm" join "$key" --server "$SERVER" "$@"
  "$dir/ironfarm" service install
fi
