#!/bin/sh
# Install flowmap from GitHub Releases.
#
#   curl -fsSL https://raw.githubusercontent.com/Grandbusta/flowmap/main/install.sh | sh
#
# Options (environment variables):
#   FLOWMAP_VERSION=v0.1.0          install a specific release (default: latest)
#   FLOWMAP_INSTALL_DIR=/usr/local/bin   where to put the binary (default: ~/.local/bin)
#
# Supports macOS (Apple silicon, Intel) and Linux (x86_64, arm64; static musl
# builds). On Windows, download the .zip from the Releases page.
set -eu

REPO="Grandbusta/flowmap"
VERSION="${FLOWMAP_VERSION:-latest}"
INSTALL_DIR="${FLOWMAP_INSTALL_DIR:-$HOME/.local/bin}"
# Override the download location (mirrors, testing). Must contain the release assets.
BASE="${FLOWMAP_DOWNLOAD_BASE:-}"

say() { printf 'flowmap: %s\n' "$*" >&2; }
fail() { say "error: $*"; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || fail "this installer needs '$1'"; }

need uname
need curl
need tar

os=$(uname -s)
arch=$(uname -m)
case "$os" in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-musl ;;
  MINGW* | MSYS* | CYGWIN*) fail "on Windows, download flowmap-x86_64-pc-windows-msvc.zip from https://github.com/$REPO/releases" ;;
  *) fail "unsupported OS: $os" ;;
esac
case "$arch" in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=aarch64 ;;
  *) fail "unsupported CPU: $arch" ;;
esac
# A shell running under Rosetta reports x86_64 on Apple silicon: prefer the native build.
if [ "$os" = apple-darwin ] && [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
  arch=aarch64
fi
target="$arch-$os"
asset="flowmap-$target.tar.gz"

if [ -z "$BASE" ]; then
  if [ "$VERSION" = latest ]; then
    BASE="https://github.com/$REPO/releases/latest/download"
  else
    BASE="https://github.com/$REPO/releases/download/$VERSION"
  fi
fi

tmp=$(mktemp -d 2>/dev/null || mktemp -d -t flowmap)
trap 'rm -rf "$tmp"' EXIT INT TERM

say "downloading $asset ($VERSION)"
curl -fsSL --retry 3 "$BASE/$asset" -o "$tmp/$asset" || fail "download failed: $BASE/$asset"
curl -fsSL --retry 3 "$BASE/$asset.sha256" -o "$tmp/$asset.sha256" || fail "download failed: $BASE/$asset.sha256"

expected=$(awk '{print $1; exit}' "$tmp/$asset.sha256")
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/$asset" | awk '{print $1}')
elif command -v shasum >/dev/null 2>&1; then
  actual=$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')
else
  fail "need sha256sum or shasum to verify the download"
fi
[ -n "$expected" ] && [ "$expected" = "$actual" ] || fail "checksum mismatch for $asset (expected $expected, got $actual)"

tar -xzf "$tmp/$asset" -C "$tmp"
[ -f "$tmp/flowmap-$target/flowmap" ] || fail "archive did not contain flowmap-$target/flowmap"

mkdir -p "$INSTALL_DIR"
cp "$tmp/flowmap-$target/flowmap" "$INSTALL_DIR/flowmap.tmp"
chmod 755 "$INSTALL_DIR/flowmap.tmp"
mv -f "$INSTALL_DIR/flowmap.tmp" "$INSTALL_DIR/flowmap"

say "installed $("$INSTALL_DIR/flowmap" --version 2>/dev/null || echo flowmap) → $INSTALL_DIR/flowmap"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) say "$INSTALL_DIR is not on your PATH; add it, e.g.: export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac
say "next, inside your project:"
say "  flowmap index                                   # build the map"
say "  claude mcp add flowmap -- flowmap mcp --root .  # let Claude Code use it"
