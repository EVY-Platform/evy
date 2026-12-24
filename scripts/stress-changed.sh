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
#   a file several test binaries share, or      each of those binaries, whole
#   one that a binary takes in with #[path]
#   crates/test-support                         every test of the crates that use it
#   a fixture                                   what the file that names it would select
# A module nextest does not know by its file's path selects the module above it. A test file that
# selects no test fails: this mapping is wrong then, or nextest does not see the file's tests.
# NOT_LISTED names the binaries of which that is known.
#
# Each test runs RUNS times, or fewer when they are so many that this takes over BUDGET runs, but
# never under MIN. The tests that only share a changed file are counted and run apart, so they do not
# take runs from the changed ones.
#
# With --profile it repeats the ignored tests which that profile of .config/nextest.toml selects, all
# counted together. Their job has just run each of them once, so when they are too many for BUDGET it
# says so and repeats none.
set -euo pipefail
export LC_ALL=C

RUNS=20
MIN=3
BUDGET=2400

# <package>/<test binary>|<why nextest has no test of it>
NOT_LISTED="evy-desktop/screenshots|it is a program that renders every screen (test = false), with a step of its own in CI"

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"
SEP=$'\034'
cd "$ROOT"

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
base=$(merge_base "$base")
if [ -n "$profile" ]; then
    RUNS=3
    BUDGET=18
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
: >"$TMP/targets"
: >"$TMP/not-listed"

# target <package> <kind: lib, bin, test or *> <binary name or *> <module path, or empty> <file> [shared]
target() {
    local reason
    reason=$(awk -F '|' -v name="$1/$3" '$1 == name { print $2 }' <<<"$NOT_LISTED")
    if [ -n "$reason" ]; then
        echo "stress-changed: $5: $3 is not repeated: $reason"
        echo "$5" >>"$TMP/not-listed"
        return
    fi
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
    if [[ ! $file =~ $TEST_FILE ]]; then
        case "$file" in
            # The fake runtime, which the tests of several binaries run.
            crates/*/src/runtime/fake.rs | crates/*/src/bin/evy-fake-agent/*) shared "$file" 'evy-fake-agent' ;;
            *) shared "$file" "\"\.\./${file#crates/*/}\"" ;;
        esac
        return
    fi
    echo "$file" >>"$TMP/mapped"
    case "$file" in
        crates/test-support/*)
            target "$package" '*' '*' "" "$file" shared
            for manifest in crates/*/Cargo.toml; do
                if grep -q "^$package" "$manifest"; then
                    target "$(package_of "$manifest")" '*' '*' "" "$file" shared
                fi
            done
            ;;
        crates/*/src/*) source_target "$file" "" ;;
        crates/*/tests/support/*)
            rest=${file#crates/*/tests/}
            name=$(basename "$rest" .rs)
            if [ "$name" = mod ] || grep -qsE "mod $name;" "${file%/support/*}/support/mod.rs"; then
                shared "$file" "^(pub(\(crate\))? )?mod support;|\"$rest\""
            else
                shared "$file" "\"$rest\""
            fi
            ;;
        *)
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

git -c core.quotePath=false diff --name-only --no-renames --diff-filter=d --no-ext-diff "$base" -- crates config/fixtures >"$TMP/files"
scripts/lib/diff-lines.sh "$base" -- crates >"$TMP/changed"

# The lines that name a changed fixture count as changed, and so do the test files they are in.
: >"$TMP/readers"
while IFS= read -r file; do
    matching git grep -nF "${file#config/}\"" -- 'crates/*.rs' | sed -E "s/^([^:]*):([0-9]+):.*/\1$SEP\2/" >>"$TMP/readers"
done < <(matching grep '^config/fixtures/' "$TMP/files")
{ matching grep '\.rs$' "$TMP/files" && cut -d "$SEP" -f 1 "$TMP/readers"; } | sort -u >"$TMP/test-files"
: >"$TMP/mapped"
while IFS= read -r file; do test_file "$file"; done <"$TMP/test-files"
cat "$TMP/readers" >>"$TMP/changed"
inline "$TMP/changed"

if [ ! -s "$TMP/targets" ] && [ ! -s "$TMP/mapped" ]; then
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

while IFS=$'\t' read -r runs others _ file _; do
    echo "$file: $runs tests to repeat, $others that this run cannot start"
done <"$TMP/selected"

# Every test file has a test somewhere in what it selected. With --profile the list has the host only.
if [ -z "$profile" ]; then
    cut -f 5 "$TMP/targets" | cat - "$TMP/mapped" | sort -u >"$TMP/expected"
    awk -F '\t' '$1 + $2 > 0 { print $4 }' "$TMP/selected" | cat - "$TMP/not-listed" | sort -u |
        comm -23 "$TMP/expected" - >"$TMP/untested"
    while IFS= read -r file; do
        violation "$file:1" T6 "this changed test file selects no test to repeat" \
            "correct how scripts/stress-changed.sh finds its tests, or make nextest list them; NOT_LISTED there is for a file that has none" \
            "an entry in NOT_LISTED for a file with tests" >&2
    done <"$TMP/untested"
    [ ! -s "$TMP/untested" ] || exit 1
fi

# filter_of <tier, or * for both>: the nextest filter of its targets that have a test to repeat.
filter_of() {
    awk -F '\t' -v tier="$1" '(tier == "*" || $5 == tier) && $1 > 0 && !($3 in seen) {
        seen[$3] = 1; printf "%s%s", sep, $3; sep = " | " }' "$TMP/selected"
}

# repeat <what> <filter>
repeat() {
    local what=$1 filter=$2 count runs
    count=$("${list[@]}" -E "$filter" | jq '[."rust-suites"[].testcases[] | select(."filter-match".status == "matches")] | length')
    # Every one of them may be in the other filter already.
    [ "$count" -gt 0 ] || return 0
    runs=$((BUDGET / count))
    if [ "$runs" -gt "$RUNS" ]; then runs=$RUNS; fi
    if [ "$runs" -lt "$MIN" ]; then runs=$MIN; fi
    if [ -n "$profile" ] && [ "$((runs * count))" -gt "$BUDGET" ]; then
        echo "stress-changed: NOT REPEATED: $count $what tests are more than $((BUDGET / MIN)), and this job already ran each once"
        return 0
    fi
    echo "stress-changed: $what: $count tests, $runs times each"
    if [ "$runs" -lt "$RUNS" ]; then echo "stress-changed: fewer than $RUNS times, because they are $count"; fi
    echo "  $filter"
    [ "$print" = 0 ] || return 0
    # A build instrumented for coverage must not add these runs to the report.
    LLVM_PROFILE_FILE=/dev/null cargo nextest run "${options[@]}" --stress-count "$runs" -E "$filter" || {
        violation "scripts/stress-changed.sh:1" T6 "a test this branch adds or touches failed in one of $runs runs (above)" \
            "find the race, in the test or in the product, and wait for the state itself" \
            "a retry, a longer timeout, or running the test alone" >&2
        return 1
    }
}

if [ -n "$profile" ]; then
    changed=$(filter_of '*')
    shared=""
else
    changed=$(filter_of "")
    shared=$(filter_of shared)
fi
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
