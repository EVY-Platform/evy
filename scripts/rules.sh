#!/usr/bin/env bash
# The structural rules of docs/rules.md that Clippy cannot check. No build, no network.
#
#   scripts/rules.sh --files <paths...>    these files only (an agent's edit hook)
#   scripts/rules.sh --staged              what is staged in git (the pre-commit hook)
#   scripts/rules.sh --all [--base <ref>] [--allow-increase]
#                                          every tracked file (check.sh and CI)
#
# Prints one line per violation and exits with 1 when there is any:
#   file:line  <id>: <what is wrong>. Fix: <the right fix>. Not: <the tempting wrong fix>. See ...
#
# C2 and F2 read changed lines only: those that differ from the last commit (--files), the staged
# ones (--staged), or those added since the merge base with <ref> (--all). By default <ref> is what
# scripts/lib/base-branch.sh finds: $EVY_BASE, the branch this one is stacked on, or the remote's
# default branch.
#
# W3 and S2 compare with that merge base too, so only --all checks them: the suppressions may not
# grow in number, nor a file over 1,000 lines in length. On the default branch itself the merge base
# is the commit being checked, so C2, F2, W3 and S2 have nothing to compare there: the pull request
# was the check. --allow-increase reports the increases of W3 and S2 and lets them pass. Only CI
# gives it, on a pull request with the owner's `rules-change` label.
#
# B2, "check.sh and CI run the same checks", compares scripts/check.sh with .github/workflows.
# Each workflow step with a `run:` ends its `- name:` line with one of these markers:
#   # check: <name>[, <name>]   it is the CI side of these `run <name> ...` lines of check.sh
#   # CI only: <why>            it is a check that check.sh does not run
#   # not a check               it is setup or reporting
# A step without a marker, a marker check.sh does not know, and a check without a step all fail.
# So does a check when none of its steps shares a telling word with its command in check.sh (a
# script's path, a cargo subcommand, a flag), so a marker cannot stay behind when a command moves.
#
# To add a rule: a rule about single lines is a function in scripts/lib/rules.awk; any other is a
# function here, in CHECKS, that prints `file\034line\034id\034what`. Give it its `advice`, and add a
# failing and a passing example to scripts/rules-test.sh.

# The awk programs' `$1` is awk's own, and CHECKS names the functions to call.
# shellcheck disable=SC2016,SC2329
set -euo pipefail
export LC_ALL=C

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
SEP=$'\034'
CHECKS="check_lines check_fixtures check_same_checks"
BASE_CHECKS="check_growth"
# S2. docs/rules.md states it too; scripts/rules-test.sh compares them.
MAX_FILE_LINES=1000

# Generated data and lock files.
SKIP='^(Cargo\.lock|config/classifier/bundle/.*|training/permissions/split_manifest\.json|.*\.(lock|jsonl|csv|cbm|sha256))$'

fail() {
    echo "rules: $*" >&2
    exit 1
}

usage() {
    fail "usage: $0 --files <paths...> | --staged | --all [--base <ref>] [--allow-increase]"
}

# <id>, the right fix, the wrong fix.
advice() {
    cat <<'END'
C1|do it now, or put the link of its issue on the same line|rewording the marker so the check misses it
C2|say what the code does today, and leave its history to the commit message|a synonym that still tells the history
C3|say what the module owns, and move each detail to the item it describes|the overflow in a // block, or lines joined to fit
C4|delete it, git keeps it|#[cfg(any())], if false, or an unused function that holds it
W2|fix the finding, or write the reason after the directive or on the comment line above it|a filler reason such as "needed"
W3|write code the lint accepts, or offset the increase; one that is needed takes the owner's `rules-change` label|one existing suppression widened to cover more code
W4|write WORKAROUND(docs/upstream/<file>) with the file that describes the limitation|rewording the comment, or an empty file
F1|handle or propagate the error; where discarding it is right, use `let _ =` under #[expect(clippy::let_underscore_must_use, reason = "...")], or a helper such as channel::tell|another pattern Clippy does not see
F2|repair the missing part or stop with an error, and in prose name what really happens|a synonym for the same behaviour
T4|name the fixture's path in the test that reads it, or delete the file; read the original of a copy|a mention in a comment, or a changed byte in a copy
T7|move the module to a sibling tests.rs|a split into two inline modules
S2|move out a part that has its own name, with its tests, to offset the increase; one that is needed takes the owner's `rules-change` label|a helpers.rs, or lines joined to fit
L5|write the path from crate::|a re-export that hides the distance
B2|run the check in both places and mark its CI step, as the header of scripts/rules.sh says|marking a check "not a check"
END
}

# matching <command...>: a search that may find nothing (exit status 1). Any other failure fails.
matching() {
    "$@" || [ $? = 1 ]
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
        "$@" -f "$ROOT/scripts/lib/source-lines.awk" -f "$ROOT/scripts/lib/rules.awk" <"$list.scan")
}

check_lines() {
    scan "$SRC" "$TMP/files" "$TMP/counts"
}

# W3 and S2. A file that did not change counts the same on both sides, so only the others are read.
check_growth() {
    # A base without this script had no such rules, so its numbers are not a limit.
    git cat-file -e "$base:scripts/rules.sh" 2>/dev/null || return 0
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

# T4. A reader names the fixture's path in a line of code. Copies are found by git's hashes: the
# index has them, and the fixtures of the working tree are hashed here.
check_fixtures() {
    local where=--cached
    if [ "$mode" = files ]; then where=--untracked; fi
    if [ "$mode" = all ]; then where=--no-color; fi
    matching grep '^config/fixtures/' "$TMP/$([ "$mode" = files ] && echo files || echo tracked)" >"$TMP/fixtures"
    [ -s "$TMP/fixtures" ] || return 0
    matching git grep -h "$where" -E 'fixtures/' -- '*.rs' '*.py' '*.sh' '*.ts' '*.mjs' '*.js' \
        ':!scripts/rules-test.sh' >"$TMP/readers"
    git -c core.quotePath=false ls-files -s | awk '{ hash = $2; sub(/^[^\t]*\t/, ""); print hash " " $0 }' >"$TMP/hashes"
    if [ "$mode" != staged ]; then
        git hash-object --no-filters --stdin-paths <"$TMP/fixtures" >"$TMP/fixture-hashes"
        paste -d ' ' "$TMP/fixture-hashes" "$TMP/fixtures" >>"$TMP/hashes"
    fi
    awk -v SEP="$SEP" -v readers="$TMP/readers" -v hashes="$TMP/hashes" '
        BEGIN {
            while ((getline text < readers) > 0) {
                if (text ~ /^[ \t]*(\/\/|#[^[!]|\*|\/\*)/) continue
                while (match(text, /fixtures\/[A-Za-z0-9_.\/-]+/)) {
                    is_read["config/" substr(text, RSTART, RLENGTH)] = 1
                    text = substr(text, RSTART + RLENGTH)
                }
            }
            while ((getline text < hashes) > 0) {
                file = substr(text, index(text, " ") + 1)
                hash[file] = substr(text, 1, index(text, " ") - 1)
            }
            for (file in hash) {
                n = ++copies[hash[file]]
                copy[hash[file], n] = file
            }
        }
        !($0 in is_read) { print $0 SEP 1 SEP "T4" SEP "no test reads this fixture" }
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
    grep -qE '^(scripts/check\.sh|\.github/workflows/)' "$TMP/files" || return 0
    (cd "$SRC" && tr '\n' '\0' <"$TMP/workflows" | xargs -0 awk -v SEP="$SEP" '
        function report(file, line, what) { print file SEP line SEP "B2" SEP what }
        # The words that tell a command: not the ones most checks share.
        function words(text, into,    n, i, list) {
            n = split(text, list, /[^A-Za-z0-9_.\/-]+/)
            for (i = 1; i <= n; i++)
                if (length(list[i]) > 3 && list[i] !~ /^(cargo|test|check|install|then|else|--workspace|--locked)$/) into[list[i]] = 1
        }
        function end_step(    n, i, list, name) {
            if (!has_run) { step = 0; return }
            if (marker == "") report(file, step, "step has no marker saying which check it is")
            else if (marker ~ /^check: /) {
                n = split(substr(marker, 8), list, /, */)
                for (i = 1; i <= n; i++) {
                    name = list[i]
                    if (!(name in command)) { report(file, step, "check.sh runs no check called \"" name "\""); continue }
                    has_step[name] = 1
                    split("", mine); split("", theirs)
                    words(command[name] " " body[command_name[name]], mine)
                    words(step_text, theirs)
                    for (word in mine) if (word in theirs) shares[name] = 1
                }
            }
            step = 0; has_run = 0
        }
        FILENAME ~ /scripts\/check\.sh$/ {
            if ($0 ~ /^[a-z_]+\(\) \{/) { name = $1; sub(/\(\)/, "", name); next }
            if ($0 ~ /^}/) { name = ""; next }
            if (name != "" && $0 !~ /^ *#/) body[name] = body[name] " " $0
            if (match($0, /(^|then) *run [a-z]/)) {
                text = substr($0, RSTART + RLENGTH - 1)
                sub(/ *(&|; fi)$/, "", text)
                split(text, part, " ")
                command[part[1]] = substr(text, length(part[1]) + 2)
                command_name[part[1]] = part[2]
                at[part[1]] = FNR
            }
            next
        }
        FNR == 1 { if (step) end_step(); steps = 0; file = FILENAME; sub(/^\.\//, "", file) }
        /^ *(#.*)?$/ { next }
        { match($0, /^ */); indent = RLENGTH }
        /^ *steps:/ { if (step) end_step(); steps = 1; item = -1; next }
        !steps { next }
        item < 0 { item = indent }
        indent < item { if (step) end_step(); steps = 0; next }
        indent == item && /^ *- / {
            if (step) end_step()
            step = FNR; marker = ""; step_text = ""
            if (match($0, / # (check: .*|CI only: .+|not a check)$/)) marker = substr($0, RSTART + 3)
        }
        /^ *(- )?run:/ && (indent == item || indent == item + 2) { has_run = 1 }
        { step_text = step_text " " $0 }
        END {
            if (step) end_step()
            for (name in command) {
                if (!has_step[name]) report("scripts/check.sh", at[name], "check \"" name "\" has no CI step")
                else if (!shares[name]) report("scripts/check.sh", at[name], "no CI step marked \"" name "\" runs its command")
            }
        }
    ' ./scripts/check.sh)
}

print_violations() {
    advice >"$TMP/advice"
    awk -F "$SEP" '
        FILENAME == ARGV[1] { split($0, part, "|"); fix[part[1]] = part[2]; wrong[part[1]] = part[3]; next }
        {
            printf "%s:%s  %s: %s. Fix: %s. Not: %s. See docs/rules.md#%s\n", $1, $2, $3, $4,
                fix[$3], wrong[$3], tolower($3)
        }' "$TMP/advice" "$1"
}

# diff_lines <git diff arguments>: the added lines as `path\034line`.
diff_lines() {
    git -c core.quotePath=false diff --unified=0 --no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/ "$@" |
        awk -v SEP="$SEP" '
        body > 0 && /^[-+]/ { body--; next }
        /^\+\+\+ / { path = substr($0, 7); sub(/\t$/, "", path); next }
        /^@@ / {
            old = $2; new = $3
            if (split(old, o, ",") < 2) o[2] = 1
            if (split(new, n, ",") < 2) n[2] = 1
            body = o[2] + n[2]
            start = substr(n[1], 2)
            for (i = 0; i < n[2]; i++) print path SEP start + i
        }'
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
base=""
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
                --base)
                    [ $# -gt 1 ] || usage
                    base=$2
                    shift
                    ;;
                --allow-increase) allow_increase=1 ;;
                *) usage ;;
            esac
            shift
        done
        ;;
esac

for tool in git awk; do
    command -v "$tool" >/dev/null || fail "$tool is not on PATH"
done

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
if [ "$mode" = files ]; then given_files "$@" >"$TMP/files"; fi
cd "$ROOT"
if [ "$mode" = staged ] && git diff --cached --quiet; then exit 0; fi

# tracked: every file; files: the ones to check; changed: the lines C2 and F2 read; SRC: the folder
# to read them in, which for --staged is a copy of what is staged.
SRC=$ROOT
git -c core.quotePath=false ls-files | matching grep -vE "$SKIP" | sort >"$TMP/tracked"
matching grep -E '^\.github/workflows/.*\.ya?ml$' "$TMP/tracked" >"$TMP/workflows"
matching grep '^docs/upstream/' "$TMP/tracked" >"$TMP/upstream"
case "$mode" in
    files)
        [ -s "$TMP/files" ] || exit 0
        git ls-files --others --exclude-standard docs/upstream >>"$TMP/upstream"
        comm -23 "$TMP/files" "$TMP/tracked" | sed "s/\$/$SEP*/" >"$TMP/changed"
        paths=()
        while IFS= read -r path; do paths+=("$path"); done <"$TMP/files"
        diff_lines HEAD -- "${paths[@]}" >>"$TMP/changed"
        ;;
    staged)
        diff_lines --cached >"$TMP/changed"
        git -c core.quotePath=false diff --cached --name-only --no-renames | sort >"$TMP/names"
        comm -12 "$TMP/names" "$TMP/tracked" >"$TMP/files"
        SRC=$TMP/staged
        mkdir "$SRC"
        # B2 compares these files whichever of them is staged.
        { cat "$TMP/files" "$TMP/workflows" && echo scripts/check.sh; } | sort -u |
            git checkout-index --prefix="$SRC/" --stdin
        ;;
    all)
        [ -n "$base" ] || base=$(scripts/lib/base-branch.sh)
        base=$(git merge-base "$base" HEAD) || fail "no merge base with the base branch"
        diff_lines "$base" >"$TMP/changed"
        # A tracked file may be deleted and not staged yet.
        while IFS= read -r path; do
            if [ -f "$path" ]; then echo "$path"; fi
        done <"$TMP/tracked" >"$TMP/files"
        cp "$TMP/files" "$TMP/tracked"
        ;;
esac

: >"$TMP/found"
if [ "$mode" = all ]; then CHECKS="$CHECKS $BASE_CHECKS"; fi
for check in $CHECKS; do "$check" >>"$TMP/found"; done
if [ "$allow_increase" = 1 ]; then
    awk -F "$SEP" -v rest="$TMP/rest" '
        $3 == "W3" || $3 == "S2" { printf "%s:%s  %s: %s. Allowed by the `rules-change` label.\n", $1, $2, $3, $4; next }
        { print > rest }' "$TMP/found"
    : >>"$TMP/rest"
    mv "$TMP/rest" "$TMP/found"
fi
[ -s "$TMP/found" ] || exit 0
sort -t "$SEP" -k 1,1 -k 2,2n -k 3,3 "$TMP/found" >"$TMP/violations"
print_violations "$TMP/violations"
exit 1
