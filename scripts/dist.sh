#!/usr/bin/env bash
# Packages the release binary with docs into dist/ and writes SHA256SUMS.txt.
# Usage: scripts/dist.sh [--check]
#   --check  verify the existing artifact instead of rebuilding it
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
[[ -n "$version" ]] || { echo "could not read the version from Cargo.toml" >&2; exit 1; }

case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) os=windows ;;
  Darwin) os=macos ;;
  Linux) os=linux ;;
  *) os="$(uname -s | tr '[:upper:]' '[:lower:]')" ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x64 ;;
  aarch64 | arm64) arch=arm64 ;;
  *) arch="$(uname -m)" ;;
esac

name="wind-pi-${version}-${os}-${arch}"
archive="dist/${name}.zip"
binary="wind-pi"
[[ "$os" == windows ]] && binary="wind-pi.exe"

if [[ "${1:-}" == "--check" ]]; then
  [[ -f "$archive" ]] || { echo "missing $archive; run scripts/dist.sh" >&2; exit 1; }
  [[ -f "$binary" ]] || true
  expected="$(cut -d' ' -f1 dist/SHA256SUMS.txt)"
  actual="$(sha256sum "$archive" | cut -d' ' -f1)"
  [[ "$expected" == "$actual" ]] || { echo "SHA256 mismatch for $archive" >&2; exit 1; }
  listing="$(unzip -l "$archive" | tr -d '\r')"
  echo "$listing" | grep -qE "[\\\\/]${binary}\$" || { echo "$archive has no $binary" >&2; exit 1; }
  size="$(echo "$listing" | grep -E "[\\\\/]${binary}\$" | awk '{ print $1 }' | head -1)"
  [[ "${size:-0}" -gt 1000000 ]] || { echo "$archive: $binary looks truncated" >&2; exit 1; }
  echo "verified $archive"
  exit 0
fi

cargo build --release --locked

rm -rf "dist/$name" "$archive"
mkdir -p "dist/$name/docs"
cp "target/release/${binary}" "dist/$name/${binary}"
cp README.md LICENSE CHANGELOG.md RELEASE_NOTES.md "dist/$name/"
cp docs/*.md "dist/$name/docs/"

# Prefer a zip implementation that writes forward-slash paths; PowerShell's
# Compress-Archive writes backslashes, which some extractors reject.
if command -v zip >/dev/null 2>&1; then
  (cd dist && zip -qr "${name}.zip" "$name")
elif [[ -x /c/Windows/System32/tar.exe ]]; then
  (cd dist && /c/Windows/System32/tar.exe -a -cf "${name}.zip" "$name")
elif command -v bsdtar >/dev/null 2>&1; then
  (cd dist && bsdtar -a -cf "${name}.zip" "$name")
else
  powershell -NoProfile -Command "Compress-Archive -Path 'dist/$name' -DestinationPath 'dist/${name}.zip' -Force"
fi

mkdir -p dist
(cd dist && sha256sum "${name}.zip" > SHA256SUMS.txt)
echo "packaged dist/${name}.zip"
