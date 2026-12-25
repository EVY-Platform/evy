#!/usr/bin/env bash
# The structural rules of docs/rules.md that Clippy cannot check. No build, no network.
#
#   scripts/rules.sh --files <paths...>    these files only (an agent's edit hook)
#   scripts/rules.sh --staged              what is staged in git (the pre-commit hook)
#   scripts/rules.sh --all [--allow-increase]
#                                          every tracked file (check.sh and CI)
#
# Prints one line per violation and exits with 1 when there is any:
#   file:line  <id>: <what is wrong>. Fix: <the right fix>. Not: <the tempting wrong fix>. See ...
# The two fixes are those of the rule in docs/rules.md.
#
# C2 and F2 read changed lines only: those that differ from the last commit (--files), the staged
# ones (--staged), or those added since the merge base with the base branch (--all), which
# scripts/lib/base-branch.sh finds: $EVY_BASE, the branch this one is stacked on, or the remote's
# default branch.
#
# W3 and S2 compare with that merge base too, so only --all checks them: the suppressions may not
# grow in number, nor a file over 1,000 lines in length. On the default branch itself the merge base
# is the commit being checked, so C2, F2, W3 and S2 have nothing to compare there: the pull request
# was the check. --allow-increase reports the increases of W3 and S2 and lets them pass. Only CI
# gives it, on a pull request with the owner's `rules-change` label.
#
# B2, "check.sh and CI run the same checks", compares the names `scripts/check.sh --list` prints, one
# a line, with those the workflows run as `scripts/check.sh --only <name>`. scripts/lib/ci-checks.awk
# says how it reads a workflow. ONE_SIDED below names the exceptions and where each does run, which
# may be the pre-push hook: `scripts/pre-push.sh --list` prints its checks.
#
# To add a rule: a rule about single lines is a function in scripts/lib/rules.awk; any other is a
# function here that prints `file\034line\034id\034what`, called at the end. Give its entry in
# docs/rules.md a **Fix:** and a **Not:**, and add a failing and a passing example to
# scripts/rules-test.sh.

# The awk programs' `$1` is awk's own.
# shellcheck disable=SC2016
set -euo pipefail
export LC_ALL=C

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"
# S2. docs/rules.md states it too; scripts/rules-test.sh compares them.
MAX_FILE_LINES=1000
# B2. The checks that check.sh and CI do not both run, one a line: `<name>|<where>|<why not in the
# others>`, where <where> is every place that runs it: CI, check.sh (its --list), pre-push, or one of the
# first two and pre-push, as `check.sh+pre-push`. An entry that is not true fails.
ONE_SIDED="coverage|check.sh+pre-push|it needs an instrumented build of every test, which is too slow for CI
diff-cover|check.sh+pre-push|it reads the instrumented tests, as coverage does
ignored-tests|check.sh+pre-push|it needs every test binary, and no CI job builds them all
stress|check.sh+pre-push|it repeats tests for up to five minutes, which is too slow for CI
live-install|CI|it installs the real Pi, Hermes and browser server where they are missing, which takes minutes and gigabytes
live-smoke|CI|scripts/pre-push.sh --live runs its tests as part of live-scripted-1 to -3
live-scripted-1|pre-push|it runs the real Pi and Hermes, and the three parts take 16 to 20 minutes together
live-scripted-2|pre-push|it runs the real Pi and Hermes, as live-scripted-1 does
live-scripted-3|pre-push|it runs the real Pi and Hermes, as live-scripted-1 does
live-stress|CI+pre-push|it repeats what live-install or a part of live-scripted has just run, on the runtimes that left
classifier-cost|pre-push|it takes a release build, and measures time, which the checks beside it in check.sh would disturb"

# Generated data and lock files.
SKIP='^(Cargo\.lock|config/classifier/bundle/.*|training/permissions/split_manifest\.json|.*\.(lock|jsonl|csv|cbm|sha256))$'

usage() {
    fail "usage: $0 --files <paths...> | --staged | --all [--allow-increase]"
}

# scan <folder> <list of files> <counts file> [<awk options>]: runs rules.awk over the files.
scan() {
    local dir=$1 list=$2 counts=$3
    shift 3
    : >"$counts"
    # JSON has no comments and is data to every rule but T4.
    matching grep -v '\.json$' "$list" | sed 's|^|./|' | tr '\n' '\0' >"$list.scan"
    [ -s "$list.scan" ] || return 0
    (cd "$dir" && xargs -0 awk -v changed="$TMP/changed" -v upstream="$TMP/upstream" -v counts="$counts" \
        "$@" -f "$ROOT/scripts/lib/source-lines.awk" -f "$ROOT/scripts/lib/test-modules.awk" \
        -f "$ROOT/scripts/lib/imports.awk" -f "$ROOT/scripts/lib/rules.awk" <"$list.scan")
}

check_lines() {
    scan "$SRC" "$TMP/files" "$TMP/counts"
}

# W3 and S2. A file that did not change counts the same on both sides, so only the others are read.
check_growth() {
    git -c core.quotePath=false diff --name-status --find-renames --no-ext-diff "$base" >"$TMP/names"
    awk -F '\t' '$1 != "A" { print $2 }' "$TMP/names" | matching grep -vE "$SKIP" >"$TMP/base-files"
    mkdir "$TMP/base"
    GIT_INDEX_FILE=$TMP/base-index git read-tree "$base"
    GIT_INDEX_FILE=$TMP/base-index git checkout-index --prefix="$TMP/base/" --stdin <"$TMP/base-files"
    scan "$TMP/base" "$TMP/base-files" "$TMP/base-counts" -v count_only=1
    awk -F "$SEP" -v SEP="$SEP" -v max_lines="$MAX_FILE_LINES" '
        # Each changed file, with the name it had at the base.
        FILENAME == ARGV[1] {
            split($0, name, "\t")
            if (name[1] == "A") was[name[2]] = ""
            else if (name[1] ~ /^R/) was[name[3]] = name[2]
            else if (name[1] != "D") was[name[2]] = name[2]
            next
        }
        FILENAME == ARGV[2] && $1 == "lines" { length_of[$2] = $3; next }
        FILENAME == ARGV[2] { kinds[$1] -= $3; more -= $3; count[$1 SEP $2] = $3; next }
        !($2 in was) { next }
        $1 == "lines" {
            before = length_of[was[$2]] + 0
            if ($2 !~ /\.(rs|py|sh|ts|mjs|js|sql|awk)$/ || $3 <= max_lines || $3 <= before) next
            print $2 SEP $3 SEP "S2" SEP "file is " $3 " lines (" (before > max_lines ? "it was " before : "limit " max_lines) ")"
            next
        }
        {
            kinds[$1] += $3; more += $3
            if ($3 > count[$1 SEP was[$2]] && (where == "" || $2 < where || ($2 == where && $4 > line))) { where = $2; line = $4 }
        }
        END {
            if (more <= 0) exit
            # Sorted, because each awk walks `kinds` in an order of its own.
            for (kind in kinds) {
                if (!kinds[kind]) continue
                for (i = ++n; i > 1 && sorted[i - 1] > kind; i--) sorted[i] = sorted[i - 1]
                sorted[i] = kind
            }
            for (i = 1; i <= n; i++) list = list (i == 1 ? "" : ", ") sorted[i] " " (kinds[sorted[i]] > 0 ? "+" : "") kinds[sorted[i]]
            print where SEP line SEP "W3" SEP more " more suppression" (more > 1 ? "s" : "") " than the base (" list ")"
        }' "$TMP/names" "$TMP/base-counts" "$TMP/counts"
}

# T4. Copies are found by git's hashes: the index has them, and the fixtures of the working tree are
# hashed here.
check_fixtures() {
    local where=""
    case "$mode" in files) where=--untracked ;; staged) where=--cached ;; esac
    matching grep '^config/fixtures/' "$TMP/$([ "$mode" = files ] && echo files || echo tracked)" >"$TMP/fixtures"
    [ -s "$TMP/fixtures" ] || return 0
    scripts/lib/fixture-readers.sh ${where:+"$where"} >"$TMP/readers"
    git -c core.quotePath=false ls-files -s | awk '{ hash = $2; sub(/^[^\t]*\t/, ""); print hash " " $0 }' >"$TMP/hashes"
    if [ "$mode" != staged ]; then
        git hash-object --no-filters --stdin-paths <"$TMP/fixtures" >"$TMP/fixture-hashes"
        paste -d ' ' "$TMP/fixture-hashes" "$TMP/fixtures" >>"$TMP/hashes"
    fi
    awk -v SEP="$SEP" -v readers="$TMP/readers" -v hashes="$TMP/hashes" '
        BEGIN {
            while ((getline text < readers) > 0) is_read[substr(text, 1, index(text, SEP) - 1)] = 1
            while ((getline text < hashes) > 0) {
                file = substr(text, index(text, " ") + 1)
                hash[file] = substr(text, 1, index(text, " ") - 1)
            }
            for (file in hash) {
                n = ++copies[hash[file]]
                copy[hash[file], n] = file
            }
        }
        !($0 in is_read) { print $0 SEP 1 SEP "T4" SEP "no code loads this fixture" }
        {
            other = ""
            for (i = 1; i <= copies[hash[$0]]; i++) {
                file = copy[hash[$0], i]
                if (file != $0 && (other == "" || file < other)) other = file
            }
            if (other != "") print $0 SEP 1 SEP "T4" SEP "fixture is a copy of " other
        }' "$TMP/fixtures"
}

# B2; the header says how.
check_same_checks() {
    if [ "$mode" != all ] && ! grep -qE '^(scripts/(check|rules|pre-push)\.sh|scripts/lib/ci-checks\.awk|\.github/workflows/)' "$TMP/files"; then
        return 0
    fi
    # check.sh may source any script, and B2 compares these files whichever of them is staged.
    if [ "$mode" = staged ]; then
        known scripts .github/workflows | git checkout-index --force --prefix="$SRC/" --stdin
    fi
    if ! bash "$SRC/scripts/check.sh" --list </dev/null >"$TMP/listed" 2>"$TMP/list-error"; then
        echo "scripts/check.sh${SEP}1${SEP}B2${SEP}--list does not print the checks ($(sed -n 1p "$TMP/list-error"))"
        return 0
    fi
    if ! bash "$SRC/scripts/pre-push.sh" --list </dev/null >"$TMP/pushed" 2>"$TMP/list-error"; then
        echo "scripts/pre-push.sh${SEP}1${SEP}B2${SEP}--list does not print the checks ($(sed -n 1p "$TMP/list-error"))"
        return 0
    fi
    known '.github/workflows/*.yml' '.github/workflows/*.yaml' >"$TMP/workflows"
    : >"$TMP/in-ci"
    if [ -s "$TMP/workflows" ]; then
        (cd "$SRC" && existing <"$TMP/workflows" | tr '\n' '\0' | xargs -0 awk -f "$ROOT/scripts/lib/ci-checks.awk") >"$TMP/in-ci"
    fi
    echo "$ONE_SIDED" >"$TMP/one-sided"
    awk -F "$SEP" -v SEP="$SEP" '
        function report(file, line, what) { print file SEP line SEP "B2" SEP what }
        # Whether an entry says that <place> does not run the check.
        function excused(name, place) { return (name in only) && !index("+" only[name] "+", "+" place "+") }
        function places(name,    list) {
            if (name in is_listed) list = list "+check.sh"
            if (name in in_ci) list = list "+CI"
            if (name in is_pushed) list = list "+pre-push"
            return list == "" ? "nowhere" : substr(list, 2)
        }
        FILENAME == ARGV[1] && /^[a-z][a-z0-9-]*$/ { is_listed[$0] = 1; next }
        FILENAME == ARGV[1] { report("scripts/check.sh", 1, "--list prints \"" $0 "\", which is not a name"); next }
        FILENAME == ARGV[2] {
            if ($0 == "") next
            n = split($0, part, "|")
            if (n < 3 || part[2] !~ /^((CI|check\.sh)(\+pre-push)?|pre-push)$/ || length(part[3]) < 10) report("scripts/rules.sh", 1, "\"" $0 "\" in ONE_SIDED does not say where it runs, or has no reason")
            only[part[1]] = part[2]
            next
        }
        FILENAME == ARGV[3] { is_pushed[$0] = 1; next }
        $3 == "" { report($1, $2, "this command runs scripts/check.sh in a way B2 does not read"); next }
        {
            in_ci[$3] = 1
            if (!($3 in is_listed) && !excused($3, "check.sh")) report($1, $2, "check.sh --list has no check called \"" $3 "\"")
        }
        END {
            for (name in is_listed) {
                any = 1
                if (!(name in in_ci) && !excused(name, "CI")) report("scripts/check.sh", 1, "no CI step runs the check \"" name "\"")
            }
            if (!any) report("scripts/check.sh", 1, "--list prints no check")
            for (name in is_pushed)
                if (!(name in is_listed) && !excused(name, "check.sh")) report("scripts/pre-push.sh", 1, "check.sh --list has no check called \"" name "\"")
            for (name in only)
                if (only[name] != places(name))
                    report("scripts/rules.sh", 1, "ONE_SIDED says that \"" name "\" runs in " only[name] ", but it runs in " places(name))
        }
    ' "$TMP/listed" "$TMP/one-sided" "$TMP/pushed" "$TMP/in-ci"
}

# The paths given to --files, relative to the root. Those outside it or ignored by git are not the
# repository's; one that does not exist is a mistake.
given_files() {
    local path dir
    for path in "$@"; do
        [ -f "$path" ] || fail "no such file: $path"
        dir=.
        case "$path" in */*) dir=${path%/*}/ ;; esac
        path=$(cd "$dir" && pwd -P)/${path##*/}
        case "$path" in "$ROOT"/*) echo "${path#"$ROOT"/}" ;; esac
    done | sort -u >"$TMP/inside"
    matching git -C "$ROOT" -c core.quotePath=false check-ignore --stdin <"$TMP/inside" | sort >"$TMP/ignored"
    comm -23 "$TMP/inside" "$TMP/ignored" | matching grep -vE "$SKIP"
}

[ $# -gt 0 ] || usage
mode=""
allow_increase=0
case "$1" in
    --files) mode=files ;;
    --staged) mode=staged ;;
    --all) mode=all ;;
    *) usage ;;
esac
shift
case "$mode" in
    files) [ $# -gt 0 ] || usage ;;
    staged) [ $# = 0 ] || usage ;;
    all)
        while [ $# -gt 0 ]; do
            case "$1" in
                --allow-increase) allow_increase=1 ;;
                *) usage ;;
            esac
            shift
        done
        ;;
esac

require_tools git awk

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
if [ "$mode" = files ]; then given_files "$@" >"$TMP/files"; fi
cd "$ROOT"
if [ "$mode" = staged ] && git diff --cached --quiet; then exit 0; fi

# known <paths or patterns...>: the files of git's index that match; for --files, new ones too.
known() {
    local new=()
    if [ "$mode" = files ]; then new=(--others --exclude-standard); fi
    git -c core.quotePath=false ls-files --cached ${new[@]+"${new[@]}"} -- "$@" | sort -u
}

# files: the ones to check; tracked: every file, but for --files; changed: the lines C2 and F2 read;
# SRC: the folder to read them in, which for --staged is a copy of what is staged.
SRC=$ROOT
if [ "$mode" != files ]; then known . | matching grep -vE "$SKIP" >"$TMP/tracked"; fi
case "$mode" in
    files)
        [ -s "$TMP/files" ] || exit 0
        paths=()
        while IFS= read -r path; do paths+=("$path"); done <"$TMP/files"
        git --literal-pathspecs -c core.quotePath=false ls-files -- "${paths[@]}" | sort |
            comm -23 "$TMP/files" - | sed "s/\$/$SEP*/" >"$TMP/changed"
        GIT_LITERAL_PATHSPECS=1 scripts/lib/diff-lines.sh HEAD -- "${paths[@]}" >>"$TMP/changed"
        ;;
    staged)
        scripts/lib/diff-lines.sh --cached >"$TMP/changed"
        git -c core.quotePath=false diff --cached --name-only --no-renames | sort >"$TMP/names"
        comm -12 "$TMP/names" "$TMP/tracked" >"$TMP/files"
        SRC=$TMP/staged
        mkdir "$SRC"
        git checkout-index --prefix="$SRC/" --stdin <"$TMP/files"
        ;;
    all)
        base=$(merge_base)
        scripts/lib/diff-lines.sh "$base" >"$TMP/changed"
        existing <"$TMP/tracked" >"$TMP/files"
        cp "$TMP/files" "$TMP/tracked"
        ;;
esac
known docs/upstream >"$TMP/upstream"

{
    check_lines
    check_fixtures
    check_same_checks
    # The counts of check_lines are one side of what it compares.
    if [ "$mode" = all ]; then check_growth; fi
} >"$TMP/found"
if [ "$allow_increase" = 1 ]; then
    awk -F "$SEP" -v rest="$TMP/rest" '
        $3 == "W3" || $3 == "S2" { printf "%s:%s  %s: %s. Allowed by the `rules-change` label.\n", $1, $2, $3, $4; next }
        { print > rest }' "$TMP/found"
    : >>"$TMP/rest"
    mv "$TMP/rest" "$TMP/found"
fi
[ -s "$TMP/found" ] || exit 0
print_violations <"$TMP/found"
exit 1
