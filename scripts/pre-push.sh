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
# run, which builds them once, instrumented: the reports read what the tests wrote. A run whose group
# ends in `+` runs beside the next one, as the two build into folders of their own. Clippy is done long
# before the tests have been built, so it does not slow down a test that watches a clock.
RUNS="
rust+       clippy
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

# stamp_of <group> <run>: the stamp the run has once it passed on the files as they are now.
stamp_of() {
    local key
    key=$(key_of "$1" "$2") || return 1
    echo "$PASSED/${2//[ =]/-}-$key"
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
running=()
# stop: ends the runs that have not ended, with all they started.
stop() {
    local pid
    for pid in ${running[@]+"${running[@]}"}; do
        [ -z "$pid" ] || kill -- "-$pid" 2>/dev/null || true
    done
}
trap 'stop; rm -rf "$TMP"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# is_to_run <group> <run>: whether it is, and says why not. Sets stamp.
is_to_run() {
    local group=$1 run=$2
    if ! grep -qx -- "$group" <<<"$affected"; then
        echo "pre-push: $run: not run, as the branch changes nothing it covers"
        return 1
    fi
    if [ "$group" = live ] && [ "$live" = 0 ]; then
        echo "pre-push: $run: not run without --live"
        return 1
    fi
    stamp=$(stamp_of "$group" "$run") || fail "$run: cannot read what it covers"
    if [ -f "$stamp" ]; then
        echo "pre-push: $run: already passed on these files"
        return 1
    fi
    if [ "$print" = 1 ]; then
        echo "pre-push: $run: to run"
        return 1
    fi
}

# start <number> <run>: starts it in a process group of its own, which stop can end, and has it write
# `<number> <exit status>` to descriptor 3 when it ends.
start() {
    local number=$1 word settings=() names=()
    for word in $2; do
        case "$word" in
            *=*) settings+=("$word") ;;
            *) names+=("$word") ;;
        esac
    done
    echo "pre-push: $2"
    set -m
    {
        status=0
        # The next lines of the table are on stdin, which the check must not read.
        env ${settings[@]+"${settings[@]}"} scripts/check.sh --only "${names[@]}" </dev/null 3>&- || status=$?
        echo "$number $status" >&3
    } &
    set +m
    running[number]=$!
}

# run_all: runs what groups, runs and stamps hold beside each other, and stops at the first that
# fails. Only the last one's output is shown as it comes: another's is shown when it fails.
run_all() {
    local number last=$((${#runs[@]} - 1)) status stamp_after
    [ "${#runs[@]}" -gt 0 ] || return 0
    for number in "${!runs[@]}"; do
        if [ "$number" = "$last" ]; then
            start "$number" "${runs[number]}"
        else
            echo "pre-push: ${runs[number]}, beside the next"
            start "$number" "${runs[number]}" >"$TMP/$number.log" 2>&1
        fi
    done
    for _ in "${runs[@]}"; do
        read -r number status <&3
        running[number]=""
        if [ "$status" != 0 ]; then
            stop
            if [ "$number" != "$last" ]; then cat "$TMP/$number.log" >&2; fi
            fail "${runs[number]} failed"
        fi
        # A file edited in the meantime was not in all of the run.
        stamp_after=$(stamp_of "${groups[number]}" "${runs[number]}")
        if [ "$stamp_after" = "${stamps[number]}" ]; then
            : >"$stamp_after"
            echo "pre-push: ${runs[number]}: passed"
        else
            echo "pre-push: ${runs[number]}: passed, but its files changed while it ran, so the next push runs it again"
        fi
    done
    groups=() runs=() stamps=() running=()
}

base=$(merge_base)
affected=$(scripts/lib/affected.sh)
mkdir -p "$PASSED"
mkfifo "$TMP/ended"
exec 3<>"$TMP/ended"
groups=() runs=() stamps=()
while read -r group run; do
    [ -n "$group" ] || continue
    if is_to_run "${group%+}" "$run"; then
        groups+=("${group%+}") runs+=("$run") stamps+=("$stamp")
    fi
    if [ "${group%+}" = "$group" ]; then run_all; fi
done <<<"$RUNS"
