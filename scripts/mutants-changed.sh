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
# cargo-mutants works on a copy of the repository and builds in target/mutants (or CARGO_TARGET_DIR),
# dependencies included, so the checkout is not changed. The report is in target/mutants-report.
#
# A test that hangs on a mutant is stopped by the `mutants` profile of .config/nextest.toml and has
# failed. A mutant that still outlasts the limit for the whole suite counts as caught, as it is not
# known which test would fail; the output names each one, because on a slow machine it may be a miss.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"
cd "$ROOT"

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
base=$(merge_base "$base")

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

out=target/mutants-report/mutants.out
# When the change has nothing to break, cargo-mutants leaves the last run's report there.
rm -rf "$out"
status=0
cargo mutants --in-diff "$diff" --output target/mutants-report --colors never \
    ${shard:+--shard "$shard"} || status=$?
# 2: some were missed; 3: some timed out, whether or not others were missed.
case "$status" in 0 | 2 | 3) ;; *) fail "cargo-mutants failed with exit status $status (above; logs in $out)" ;; esac
if [ -s "$out/timeout.txt" ]; then
    echo "mutants-changed: over the time limit and counted as caught; check these by hand:"
    sed 's/^/  /' "$out/timeout.txt"
fi
[ -s "$out/missed.txt" ] || exit 0
while IFS=: read -r file line _ change; do
    violation "$file:$line" T5 "the tests pass with this change:$change" \
        "add or strengthen a test that fails when this line is wrong" \
        "deleting the code path's test, or marking the function with a skip attribute"
done <"$out/missed.txt"
exit 1
