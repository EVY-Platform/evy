#!/usr/bin/env bash
# Rule T6: run the tests a branch adds or touches again and again, and fail when any run fails.
#
#   scripts/stress-changed.sh [--base <ref>] [--profile <nextest profile>] [--print]
#
# <ref> is by default what scripts/lib/base-branch.sh finds; what differs from the merge base with it
# counts, staged or not. A new file counts once git knows it (`git add`). --print shows the selection and
# runs nothing.
#
# A changed file selects tests like this:
#   a file of a test binary, or a tests.rs      the tests of its module; a binary's root file, all of it
#   an inline #[cfg(test)] module               the module, when one of its lines changed
#   a file several test binaries share          each of those binaries, whole
#   crates/test-support                         every test of the crates that use it
#   a fixture                                   what the file that names it would select
# A module nextest does not know by its file's path selects the module above it, so no change is
# passed over.
#
# Without --profile it runs the tests that are not ignored: RUNS times each, or fewer when they are
# so many that this takes over MAX_TEST_RUNS (never under MIN_RUNS). The tests that only share a
# changed file are counted and run apart, so they do not take runs from the changed ones. With
# --profile it runs the ignored tests which that profile of .config/nextest.toml selects: LIVE_RUNS
# times, or once when they are more than MAX_LIVE_TESTS. The output says which.
set -euo pipefail
export LC_ALL=C

RUNS=20
MIN_RUNS=3
MAX_TEST_RUNS=2400
LIVE_RUNS=3
MAX_LIVE_TESTS=6

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
SEP=$'\034'
cd "$ROOT"

fail() {
    echo "stress-changed: $*" >&2
    exit 1
}

base="" profile="" print=0
while [ $# -gt 0 ]; do
    case "$1" in
        --base) base=${2:-} && shift ;;
        --profile) profile=${2:-} && shift ;;
        --print) print=1 ;;
        *) fail "usage: $0 [--base <ref>] [--profile <nextest profile>] [--print]" ;;
    esac
    shift
done
[ -n "$base" ] || base=$(scripts/lib/base-branch.sh)
base=$(git merge-base "$base" HEAD) || fail "no merge base with the base branch"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
: >"$TMP/targets"

# target <package> <kind: lib, bin, test or *> <binary name or *> <module path, or empty> <file> [shared]
target() {
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5" "${6-}" >>"$TMP/targets"
}

# The package a file is in: its name can differ from its folder's.
package_of() {
    sed -nE 's/^name = "(.*)"$/\1/p' "$(cut -d / -f 1,2 <<<"$1")/Cargo.toml" | head -n 1
}

# The module path of a file under a crate's src/, or under the folder of a test binary.
module_of() {
    local path=${1%.rs}
    path=${path%/mod}
    case "$path" in lib | main | mod) path="" ;; esac
    echo "${path//\//::}"
}

# source_target <file> <module inside it>: what a file under crates/<package>/src compiles into.
source_target() {
    local file=$1 inner=$2 package rest name module
    package=$(package_of "$file")
    rest=${file#crates/*/src/}
    case "$rest" in
        main.rs) target "$package" bin '*' "$inner" "$file" ;;
        bin/*)
            name=${rest#bin/}
            name=${name%%/*}
            module=${rest#bin/"${name}"}
            module=$(module_of "${module#/}")
            target "$package" bin "${name%.rs}" "${module:+$module::}$inner" "$file"
            ;;
        *)
            module=$(module_of "$rest")
            [ -z "$module" ] || [ -z "$inner" ] || module="$module::"
            target "$package" lib '*' "$module$inner" "$file"
            ;;
    esac
}

# shared <file> <pattern>: the root file of every test binary of the crate that matches.
shared() {
    local file=$1 pattern=$2 package root
    package=$(package_of "$file")
    for root in "$(cut -d / -f 1,2 <<<"$file")/tests"/*.rs; do
        [ -f "$root" ] || continue
        if grep -qE "$pattern" "$root"; then target "$package" test "$(basename "$root" .rs)" "" "$file" shared; fi
    done
}

test_file() {
    local file=$1 package rest name manifest
    package=$(package_of "$file")
    case "$file" in
        crates/test-support/*)
            target "$package" '*' '*' "" "$file" shared
            for manifest in crates/*/Cargo.toml; do
                if grep -q "^$package" "$manifest"; then
                    target "$(package_of "$manifest")" '*' '*' "" "$file" shared
                fi
            done
            ;;
        # The fake runtime, which the tests of several binaries run.
        crates/*/src/runtime/fake.rs | crates/*/src/bin/evy-fake-agent/*) shared "$file" 'evy-fake-agent' ;;
        crates/*/src/*tests.rs | crates/*/src/*/tests/*) source_target "$file" "" ;;
        crates/*/tests/support/*)
            rest=${file#crates/*/tests/}
            name=$(basename "$rest" .rs)
            if [ "$name" = mod ] || grep -qsE "mod $name;" "${file%/support/*}/support/mod.rs"; then
                shared "$file" "^(pub(\(crate\))? )?mod support;|\"$rest\""
            else
                shared "$file" "\"$rest\""
            fi
            ;;
        crates/*/tests/*)
            rest=${file#crates/*/tests/}
            name=${rest%%/*}
            case "$rest" in
                */*) target "$package" test "$name" "$(module_of "${rest#*/}")" "$file" ;;
                *) target "$package" test "${name%.rs}" "" "$file" ;;
            esac
            ;;
    esac
}

# inline <list of changed lines as path\034line>: the inline test modules those lines are in.
inline() {
    local list=$1 path module
    cut -d "$SEP" -f 1 "$list" | matching grep -E '^crates/[^/]+/src/.*\.rs$' | sort -u >"$list.files"
    [ -s "$list.files" ] || return 0
    sed 's|^|./|' "$list.files" | tr '\n' '\0' | xargs -0 awk -v changed="$list" \
        -f scripts/lib/source-lines.awk -f scripts/lib/test-modules.awk -f scripts/lib/changed-tests.awk >"$list.modules"
    while IFS="$SEP" read -r path module; do source_target "$path" "$module"; done <"$list.modules"
}

# matching <command...>: a search that may find nothing (exit status 1). Any other failure fails.
matching() {
    "$@" || [ $? = 1 ]
}

git -c core.quotePath=false diff --name-only --no-renames --diff-filter=d --no-ext-diff "$base" -- crates config/fixtures >"$TMP/files"
scripts/lib/diff-lines.sh "$base" -- crates >"$TMP/changed"

# The lines that name a changed fixture count as changed, and so do the test files they are in.
: >"$TMP/readers"
while IFS= read -r file; do
    matching git grep -nF "${file#config/}\"" -- 'crates/*.rs' | sed -E "s/^([^:]*):([0-9]+):.*/\1$SEP\2/" >>"$TMP/readers"
done < <(matching grep '^config/fixtures/' "$TMP/files")
{ matching grep '\.rs$' "$TMP/files" && cut -d "$SEP" -f 1 "$TMP/readers"; } | sort -u >"$TMP/test-files"
while IFS= read -r file; do test_file "$file"; done <"$TMP/test-files"
cat "$TMP/readers" >>"$TMP/changed"
inline "$TMP/changed"

if [ ! -s "$TMP/targets" ]; then
    echo "stress-changed: no test changed"
    exit 0
fi

# The profiles are all of the host's tests, and the jobs that run them do not build the desktop.
options=(--workspace --locked)
if [ -n "$profile" ]; then options=(-p evy-host --locked --profile "$profile" --run-ignored only); fi
list=(cargo nextest list "${options[@]}" --message-format json)
"${list[@]}" >"$TMP/tests.json"

# One line for each target: how many tests it selects that this run can start, how many others, the
# nextest filter, and the file. The module path loses its last part until a test matches.
jq -r --arg profile "$profile" --rawfile targets "$TMP/targets" '
    [."rust-suites"[] | {package: ."package-name", kind, name: ."binary-name", id: ."binary-id"} as $binary
        | .testcases | to_entries[] | $binary + {test: .key,
            runs: (if $profile == "" then .value.ignored | not else .value."filter-match".status == "matches" end)}] as $tests
    | def shorter: if test("::tests::[^:]+$") then sub("::tests::[^:]+$"; "") elif test("::") then sub("::[^:]*$"; "") else "" end;
      def narrow($module): . as $of | if $module == "" then {module: "", tests: $of}
        else [$of[] | select(.test | startswith($module + "::"))]
            | if length > 0 then {module: $module, tests: .} else . as $none | $of | narrow($module | shorter) end end;
    $targets | split("\n")[] | select(. != "") | split("\t") as [$package, $kind, $name, $module, $file, $tier]
    | [$tests[] | select(.package == $package and ($kind == "*" or .kind == $kind) and ($name == "*" or .name == $name))]
    | narrow($module)
    | .module as $module
    | ([.tests[] | select(.runs)] | length) as $runs
    | ([.tests[].id] | unique | map("binary_id(=" + . + ")") | join(" | ")) as $binaries
    | [$runs, (.tests | length) - $runs,
        (if $binaries == "" then "none()" elif $module == "" then "(" + $binaries + ")"
            else "((" + $binaries + ") & test(/^" + $module + "::/))" end), $file, $tier] | @tsv
' "$TMP/tests.json" | sort -u >"$TMP/selected"

if [ -z "$profile" ]; then
    echo "stress-changed: ignored tests are repeated in the CI job that can run them (--profile)"
fi

# filter_of <empty or shared>: the nextest filter of its targets that have a test to repeat.
filter_of() {
    awk -F '\t' -v tier="$1" '$5 == tier && $1 > 0 && !($3 in seen) { seen[$3] = 1; printf "%s%s", sep, $3; sep = " | " }' "$TMP/selected"
}

# repeat <what> <filter>
repeat() {
    local what=$1 filter=$2 count runs full=$RUNS
    count=$("${list[@]}" -E "$filter" | jq '[."rust-suites"[].testcases[] | select(."filter-match".status == "matches")] | length')
    # Every one of them may be in the other filter already.
    [ "$count" -gt 0 ] || return 0
    if [ -z "$profile" ]; then
        runs=$((MAX_TEST_RUNS / count))
        if [ "$runs" -gt "$RUNS" ]; then runs=$RUNS; fi
        if [ "$runs" -lt "$MIN_RUNS" ]; then runs=$MIN_RUNS; fi
    else
        full=$LIVE_RUNS
        runs=$LIVE_RUNS
        if [ "$count" -gt "$MAX_LIVE_TESTS" ]; then runs=1; fi
    fi
    echo "stress-changed: $what: $count tests, $runs times each"
    if [ "$runs" -lt "$full" ]; then echo "stress-changed: fewer than $full times, because they are $count"; fi
    echo "  $filter"
    [ "$print" = 0 ] || return 0
    # A build instrumented for coverage must not add these runs to the report.
    LLVM_PROFILE_FILE=/dev/null cargo nextest run "${options[@]}" --stress-count "$runs" -E "$filter" || {
        echo "scripts/stress-changed.sh:1  T6: a test this branch adds or touches failed in one of $runs runs (above). Fix: find the race, in the test or in the product, and wait for the state itself. Not: a retry, a longer timeout, or running the test alone. See docs/rules.md#t6" >&2
        return 1
    }
}

while IFS=$'\t' read -r runs others _ file _; do
    echo "$file: $runs tests to repeat, $others that this run cannot start"
done <"$TMP/selected"
changed=$(filter_of "")
shared=$(filter_of shared)
if [ -z "$changed$shared" ]; then
    echo "stress-changed: no test to repeat here"
    exit 0
fi
status=0
if [ -n "$changed" ]; then repeat "changed" "$changed" || status=1; fi
if [ -n "$shared" ]; then
    repeat "sharing a changed file" "($shared)${changed:+ - ($changed)}" || status=1
fi
exit "$status"
