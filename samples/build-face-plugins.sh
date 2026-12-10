#!/usr/bin/env bash
# Builds the 12-face sample components and copies them into testdata/.
#
# Each sample stands alone (its own `[workspace]` table), so it never enters the
# main workspace build. Requires the `wasm32-wasip2` target:
#   rustup target add wasm32-wasip2
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"

for dir in "$here"/*/; do
  name="$(basename "$dir")"
  [ -f "$dir/Cargo.toml" ] || continue
  echo "building $name"
  (cd "$dir" && cargo build --target wasm32-wasip2 --release)
  artifact="$dir/target/wasm32-wasip2/release/${name//-/_}.wasm"
  if [ -f "$artifact" ]; then
    cp "$artifact" "$root/testdata/wt.$name.wasm"
    echo "  -> testdata/wt.$name.wasm"
  fi
done
