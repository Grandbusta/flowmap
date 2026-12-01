#!/usr/bin/env bash
# Build and package the `flowmap` binary for one target into dist/:
#   dist/flowmap-<target>.tar.gz (or .zip on Windows) and a matching .sha256
# Used by .github/workflows/release.yml and for local testing.
#
#   scripts/package.sh [target]     # default: the host target
set -euo pipefail

target="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
name="flowmap-$target"
bin=flowmap
[[ "$target" == *windows* ]] && bin=flowmap.exe

cargo build --release --locked --target "$target" -p flowmap --bin flowmap

rm -rf "dist/$name"
mkdir -p "dist/$name"
cp "target/$target/release/$bin" README.md LICENSE "dist/$name/"

cd dist
if [[ "$target" == *windows* ]]; then
  archive="$name.zip"
  rm -f "$archive"
  7z a -bd "$archive" "$name" >/dev/null
else
  archive="$name.tar.gz"
  tar -czf "$archive" "$name"
fi
rm -rf "$name"

if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "$archive" > "$archive.sha256"
else
  shasum -a 256 "$archive" > "$archive.sha256"
fi
echo "dist/$archive"
