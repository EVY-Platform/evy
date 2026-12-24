#!/usr/bin/env bash
# Rule T5: break each changed line of the permission engine, one at a time, and fail when the tests
# still pass (cargo-mutants, on what .cargo/mutants.toml names).
#
#   scripts/mutants-changed.sh [--base <ref>] [--shard <k>/<n>] [--touched]
#
# <ref> is by default what scripts/lib/base-branch.sh finds; what differs from the merge base with it
# counts, staged or not. --shard tests one part of the mutants, from 0/<n>. --touched only prints whether
# the branch changes a file the mutants are made in, `true` or `false`, and needs no cargo.
#
# cargo-mutants works on a copy of the repository and builds in target/mutants, so the checkout is
# not changed; CI sets CARGO_TARGET_DIR to share its cached dependencies. The report is in
# target/mutants-report.
#
# A mutant that makes the tests hang counts as caught: the test that waits for it fails at its own
# deadline, after cargo-mutants stopped waiting.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$ROOT"

fail() {
    echo "mutants-changed: $*" >&2
    exit 1
}

base="" shard="" touched=0
while [ $# -gt 0 ]; do
    case "$1" in
        --base) base=${2:-} && shift ;;
        --shard) shard=${2:-} && shift ;;
        --touched) touched=1 ;;
        *) fail "usage: $0 [--base <ref>] [--shard <k>/<n>] [--touched]" ;;
    esac
    shift
done
[ -n "$base" ] || base=$(scripts/lib/base-branch.sh)
base=$(git merge-base "$base" HEAD) || fail "no merge base with the base branch"

paths=()
while IFS= read -r glob; do paths+=(":(glob)$glob"); done \
    < <(sed -nE '/^examine_globs = \[$/,/^\]$/s/^ *"(.*)",$/\1/p' .cargo/mutants.toml)
[ "${#paths[@]}" -gt 0 ] || fail "no examine_globs in .cargo/mutants.toml"

mkdir -p target/mutants-report
diff=$ROOT/target/mutants-report/changes.diff
git diff --no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/ "$base" -- "${paths[@]}" >"$diff"
if [ "$touched" = 1 ]; then
    if [ -s "$diff" ]; then echo true; else echo false; fi
    exit 0
fi
if [ ! -s "$diff" ]; then
    echo "mutants-changed: no change in the code that .cargo/mutants.toml names"
    exit 0
fi

export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target/mutants}
# The tests load the classifier library from the target directory.
if [ "$CARGO_TARGET_DIR" != "$ROOT/target" ]; then
    mkdir -p "$CARGO_TARGET_DIR"
    ln -sfn "$ROOT/target/classifier" "$CARGO_TARGET_DIR/classifier"
fi
# Each mutant changes one line of one crate: reuse the rest of it, and leave out debug info.
export CARGO_INCREMENTAL=1 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0

status=0
cargo mutants --in-diff "$diff" --output target/mutants-report --colors never \
    ${shard:+--shard "$shard"} || status=$?
missed=target/mutants-report/mutants.out/missed.txt
# 2: some were missed; 3: some timed out, whether or not others were missed.
case "$status" in
    0) exit 0 ;;
    2 | 3) [ -s "$missed" ] || exit 0 ;;
    *) fail "cargo-mutants failed with exit status $status (above; logs in target/mutants-report/mutants.out)" ;;
esac
sed -E 's|^([^:]+:[0-9]+):[0-9]+: (.*)$|\1  T5: the tests pass with this change: \2. Fix: add or strengthen a test that fails when this line is wrong. Not: deleting the code path'"'"'s test, or marking the function with a skip attribute. See docs/rules.md#t5|' \
    "$missed"
exit 1
