#!/usr/bin/env bash
# Rule T6: run the tests a branch adds or touches again and again, and fail when any run fails.
#
#   scripts/stress-changed.sh [--profile <nextest profile>] [--print]
#
# What differs from the merge base with the branch scripts/lib/base-branch.sh finds counts, staged or
# not. A new file counts once git knows it (`git add`). --print shows the selection and
# runs nothing.
#
# A changed file selects tests like this:
#   a file of a test binary, or a tests.rs      the tests of its module; a binary's root file, all of it
#   an inline #[cfg(test)] module               the module, when one of its lines changed
#   a file several test binaries share, or      each of those binaries, whole
#   one that a binary takes in with #[path]
#   crates/test-support                         every test of the crates that use it
#   a fixture                                   what the file that names it would select
# scripts/lib/test-targets.awk finds them, by the file's place or its #[path]. A module nextest does not
# know selects the module above it. A test file that selects no test fails: this mapping is wrong
# then, or nextest does not see the file's tests.
# NOT_LISTED names the binaries of which that is known.
#
# Each test runs RUNS times, or fewer when they are so many that this takes over BUDGET runs, but
# never under MIN. The tests that only share a changed file are counted and run apart, so they do not
# take runs from the changed ones.
#
# With --profile it repeats the ignored tests which that profile of .config/nextest.toml selects, all
# counted together. The live-scripted check has just run each of them once, so when they are too many for BUDGET it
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
cd "$ROOT"

profile="" print=0
while [ $# -gt 0 ]; do
    case "$1" in
        --profile) profile=${2:-} && shift ;;
        --print) print=1 ;;
        *) fail "usage: $0 [--profile <nextest profile>] [--print]" ;;
    esac
    shift
done
base=$(merge_base)
if [ -n "$profile" ]; then
    RUNS=3
    BUDGET=18
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

git -c core.quotePath=false diff --name-only --no-renames --diff-filter=d --no-ext-diff "$base" -- crates config/fixtures >"$TMP/files"
scripts/lib/diff-lines.sh "$base" -- crates >"$TMP/changed"

# The lines that load a changed fixture count as changed, and so do the test files they are in.
: >"$TMP/readers"
if grep -q '^config/fixtures/' "$TMP/files"; then
    scripts/lib/fixture-readers.sh | awk -F "$SEP" -v OFS="$SEP" -v files="$TMP/files" '
        BEGIN { while ((getline file < files) > 0) is_changed[file] = 1 }
        ($1 in is_changed) && $2 ~ /^crates\/.*\.rs$/ { print $2, $3 }' >"$TMP/readers"
fi
cat "$TMP/readers" >>"$TMP/changed"
{ matching grep '\.rs$' "$TMP/files" && cut -d "$SEP" -f 1 "$TMP/readers"; } | sort -u >"$TMP/test-files"

# The inline test modules with a changed line.
: >"$TMP/modules"
cut -d "$SEP" -f 1 "$TMP/changed" | matching grep -E '^crates/[^/]+/src/.*\.rs$' | sort -u >"$TMP/sources"
if [ -s "$TMP/sources" ]; then
    sed 's|^|./|' "$TMP/sources" | tr '\n' '\0' | xargs -0 awk -v changed="$TMP/changed" \
        -f scripts/lib/source-lines.awk -f scripts/lib/test-modules.awk -f scripts/lib/changed-tests.awk >"$TMP/modules"
fi

{
    git -c core.quotePath=false ls-files --cached --others --exclude-standard -- \
        ':(glob)crates/*/Cargo.toml' ':(glob)crates/*/tests/*.rs' ':(glob)crates/*/tests/support/mod.rs' | existing
    matching git -c core.quotePath=false grep -l --untracked -F '#[path' -- 'crates/*.rs'
} | sort -u | tr '\n' '\0' | xargs -0 awk -v test_files="$TMP/test-files" -v modules="$TMP/modules" -v pattern="$TEST_FILE" \
    -f scripts/lib/test-targets.awk >"$TMP/found"

# What NOT_LISTED names is left out, and said. With --profile all tests are counted together.
echo "$NOT_LISTED" >"$TMP/exceptions"
: >"$TMP/not-listed"
awk -F '\t' -v OFS='\t' -v exceptions="$TMP/exceptions" -v left_out="$TMP/not-listed" -v profile="$profile" '
    BEGIN { while ((getline entry < exceptions) > 0) { split(entry, part, "|"); reason[part[1]] = part[2] } }
    $1 != "target" { next }
    ($2 "/" $4) in reason {
        print "stress-changed: " $6 ": " $4 " is not repeated: " reason[$2 "/" $4] >"/dev/stderr"
        print $6 >left_out
        next
    }
    { print $2, $3, $4, $5, $6, (profile == "" ? $7 : "changed") }' "$TMP/found" >"$TMP/targets"
awk -F '\t' '$1 == "file" { print $2 }' "$TMP/found" >"$TMP/mapped"

if [ ! -s "$TMP/targets" ] && [ ! -s "$TMP/mapped" ]; then
    echo "stress-changed: no test changed"
    exit 0
fi

# The profiles are all of the host's tests, so the desktop is not built for them.
options=(--workspace --locked)
if [ -n "$profile" ]; then options=(-p evy-host --locked --profile "$profile" --run-ignored only); fi
cargo nextest list "${options[@]}" --message-format json >"$TMP/tests.json"

# One line `target` for each: how many tests it selects that this run can start, how many others, the
# nextest filter, the file, and `changed` or `shared`. The module path loses its last part until a
# test matches. One line `test` for each of those this run can start.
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
    | ("test\t" + $tier + "\t" + (.tests[] | select(.runs) | .id + " " + .test)),
        (["target", $runs, (.tests | length) - $runs,
        (if $binaries == "" then "none()" elif $module == "" then "(" + $binaries + ")"
            else "((" + $binaries + ") & test(/^" + $module + "::/))" end), $file, $tier] | @tsv)
' "$TMP/tests.json" | sort -u >"$TMP/selection"
matching grep '^target' "$TMP/selection" | cut -f 2- >"$TMP/selected"

if [ -z "$profile" ]; then
    echo "stress-changed: ignored tests are repeated by the pre-push hook, with --profile"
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
        echo "$file${SEP}1${SEP}T6${SEP}this changed test file selects no test to repeat; correct how scripts/lib/test-targets.awk finds its tests, or make nextest list them (NOT_LISTED in scripts/stress-changed.sh is for a file that has none)"
    done <"$TMP/untested" | print_violations >&2
    [ ! -s "$TMP/untested" ] || exit 1
fi

# filter_of <tier>: the nextest filter of its targets that have a test to repeat.
filter_of() {
    awk -F '\t' -v tier="$1" '$5 == tier && $1 > 0 && !($3 in seen) {
        seen[$3] = 1; printf "%s%s", sep, $3; sep = " | " }' "$TMP/selected"
}

# count_of <tier>: how many tests its filter stands for. Those of `shared` leave out the changed ones.
count_of() {
    awk -F '\t' -v tier="$1" '
        $1 != "test" { next }
        $2 == "changed" { is_changed[$3] = 1 }
        $2 == tier { is_in[$3] = 1 }
        END { for (test in is_in) if (tier == "changed" || !(test in is_changed)) n++; print n + 0 }' "$TMP/selection"
}

# repeat <what> <how many tests> <filter>
repeat() {
    local what=$1 count=$2 filter=$3 runs
    # Every one of them may be in the other filter already.
    [ "$count" -gt 0 ] || return 0
    runs=$((BUDGET / count))
    if [ "$runs" -gt "$RUNS" ]; then runs=$RUNS; fi
    if [ "$runs" -lt "$MIN" ]; then runs=$MIN; fi
    if [ -n "$profile" ] && [ "$((runs * count))" -gt "$BUDGET" ]; then
        echo "stress-changed: NOT REPEATED: $count $what tests are more than $((BUDGET / MIN)), and the live-scripted check already ran each once"
        return 0
    fi
    echo "stress-changed: $what: $count tests, $runs times each"
    if [ "$runs" -lt "$RUNS" ]; then echo "stress-changed: fewer than $RUNS times, because they are $count"; fi
    echo "  $filter"
    [ "$print" = 0 ] || return 0
    # A build instrumented for coverage must not add these runs to the report.
    LLVM_PROFILE_FILE=/dev/null cargo nextest run "${options[@]}" --stress-count "$runs" -E "$filter" || {
        echo "scripts/stress-changed.sh${SEP}1${SEP}T6${SEP}a test this branch adds or touches failed in one of $runs runs (above)" |
            print_violations >&2
        return 1
    }
}

changed=$(filter_of changed)
shared=$(filter_of shared)
if [ -z "$changed$shared" ]; then
    echo "stress-changed: no test to repeat here"
    exit 0
fi
status=0
if [ -n "$changed" ]; then repeat "changed" "$(count_of changed)" "$changed" || status=1; fi
if [ -n "$shared" ]; then
    repeat "sharing a changed file" "$(count_of shared)" "($shared)${changed:+ - ($changed)}" || status=1
fi
exit "$status"
