#!/usr/bin/env bash
# Runs the release benchmarks: startup latency, append p99, and listing ten
# thousand sessions. Kept out of `cargo test` (the tests are `#[ignore]`d) so
# the regular suite stays fast.
#
# Usage: scripts/bench.sh
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

cargo test --release --test bench -- --ignored --nocapture
