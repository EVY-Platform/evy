#!/usr/bin/env bash
# The pre-push hook (.pre-commit-config.yaml): run the checks that are too slow for CI, those that
# cover something the branch changes. The live tests take about 20 minutes, so only --live runs them.
#
#   scripts/pre-push.sh          run them without the live tests, and stop at the first that fails
#   scripts/pre-push.sh --live   run the live tests too
#   scripts/pre-push.sh --print  say what it would run, and run nothing (with --live, of them too)
#   scripts/pre-push.sh --list   print the name of every check it can run (rules B2 and T2 read it)
#
# scripts/lib/affected.sh says what the branch changes. A check that passed is not run again on the
# same files: target/check/passed has a stamp for it, named for those files and for the base they are
# compared with. So this script can run by hand before the push, which then has nothing left to run.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"
cd "$ROOT"
PASSED=target/check/passed

# Each line is one run of scripts/check.sh: the group of scripts/lib/affected.sh it covers, the
# variables it needs and the names it gives to --only. Everything that reads the test binaries is one
# run, which builds them once, instrumented: the reports read what the tests wrote.
RUNS="
rust        clippy
rust        tests-host tests-desktop doctests screenshots ignored-tests coverage diff-cover stress
live        live-scripted-1
live        EVY_LIVE_PROFILE=live-scripted-1 live-stress
live        live-scripted-2
live        EVY_LIVE_PROFILE=live-scripted-2 live-stress
live        live-scripted-3
live        EVY_LIVE_PROFILE=live-scripted-3 live-stress
classifier  classifier-cost
"

# key_of <group> <run>: a hash of the run, the group's files as they are now, and what they were at
# the base. A copy of git's index takes the changes that are not staged, so that staging or committing
# them does not change the hash. Joined by `&&`, as `set -e` does not apply in the `$(...)` it is
# called in.
key_of() {
    local list path paths=()
    list=$(scripts/lib/affected.sh --paths "$1") || return 1
    while IFS= read -r path; do paths+=("$path"); done <<<"$list"
    cp "$(git rev-parse --git-path index)" "$TMP/index" &&
        GIT_INDEX_FILE=$TMP/index git add --update &&
        {
            echo "$2" &&
                GIT_INDEX_FILE=$TMP/index git ls-files -s -- "${paths[@]}" &&
                GIT_INDEX_FILE=$TMP/index git diff --cached --raw --no-abbrev --no-renames "$base" -- "${paths[@]}"
        } | git hash-object --stdin
}

print=0 live=0
usage="usage: $0 [--live] [--print] | --list"
if [ "$*" = --list ]; then
    awk '{ for (i = 2; i <= NF; i++) if ($i !~ /=/) print $i }' <<<"$RUNS" | sort -u
    exit 0
fi
for option in "$@"; do
    case "$option" in
        --print) print=1 ;;
        --live) live=1 ;;
        *) fail "$usage" ;;
    esac
done

# Git sets these for a hook. A test that makes a repository of its own would write to this one.
while IFS= read -r name; do unset "$name"; done < <(git rev-parse --local-env-vars)

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
base=$(merge_base)
affected=$(scripts/lib/affected.sh)
mkdir -p "$PASSED"
while read -r group run; do
    [ -n "$group" ] || continue
    if ! grep -qx -- "$group" <<<"$affected"; then
        echo "pre-push: $run: not run, as the branch changes nothing it covers"
        continue
    fi
    if [ "$group" = live ] && [ "$live" = 0 ]; then
        echo "pre-push: $run: not run without --live"
        continue
    fi
    key=$(key_of "$group" "$run")
    stamp="$PASSED/${run//[ =]/-}-$key"
    if [ -f "$stamp" ]; then
        echo "pre-push: $run: already passed on these files"
        continue
    fi
    if [ "$print" = 1 ]; then
        echo "pre-push: $run: to run"
        continue
    fi
    echo "pre-push: $run"
    settings=() names=()
    for word in $run; do
        case "$word" in
            *=*) settings+=("$word") ;;
            *) names+=("$word") ;;
        esac
    done
    # The next lines of the table are on stdin, which the check must not read.
    env ${settings[@]+"${settings[@]}"} scripts/check.sh --only "${names[@]}" </dev/null || fail "$run failed"
    # A file edited in the meantime was not in all of the run.
    key_after=$(key_of "$group" "$run")
    if [ "$key_after" = "$key" ]; then
        : >"$stamp"
    else
        echo "pre-push: $run: passed, but its files changed while it ran, so the next push runs it again"
    fi
done <<<"$RUNS"
