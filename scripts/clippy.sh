#!/usr/bin/env bash
# Clippy on every target, warnings as errors. The screenshots target has `test = false` (it is a
# renderer the test runners must not start), so --all-targets leaves it out, even when it is
# named in the same command: it gets its own.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --locked -p evy-desktop --test screenshots -- -D warnings
