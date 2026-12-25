# Shared by the scripts of the rules, which source it: rules.sh, layers.sh, rules-change.sh,
# ignored-tests.sh, stress-changed.sh, pre-push.sh, lib/affected.sh and lib/git-hooks.sh. Sourcing it runs nothing.
# shellcheck shell=bash

# What a test file is under crates/: T6 repeats those that change. The inline test modules are found
# by scripts/lib/test-modules.awk.
export TEST_FILE='^crates/(test-support|[^/]+/tests)/|/tests([.]rs$|/)'

# Separates the fields of the lines the scripts pass on: no path or message has it.
export SEP=$'\034'

RULES_DOC=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)/docs/rules.md

fail() {
    echo "$(basename "$0" .sh): $*" >&2
    exit 1
}

# require_tools <command...>
require_tools() {
    local tool
    for tool in "$@"; do
        command -v "$tool" >/dev/null || fail "$tool is not on PATH"
    done
}

# matching <command...>: a search that may find nothing (exit status 1). Any other failure fails.
matching() {
    "$@" || [ $? = 1 ]
}

# The paths on stdin that are files: one that git tracks may be deleted and not staged yet.
existing() {
    local path
    while IFS= read -r path; do
        if [ -f "$path" ]; then echo "$path"; fi
    done
}

# The commit to compare with: the merge base with the branch scripts/lib/base-branch.sh finds. Runs
# in the root of the repository.
merge_base() {
    local base
    base=$(scripts/lib/base-branch.sh) || exit 1
    git merge-base "$base" HEAD || fail "no merge base with the base branch"
}

# Prints the violations on stdin, `file\034line\034id\034what` lines, sorted and in the one shape
# they have. The right fix and the wrong one are the **Fix:** and **Not:** paragraphs of the rule in
# docs/rules.md; a rule without them is an error.
print_violations() {
    sort -t "$SEP" -k 1,1 -k 2,2n -k 3,3 | awk -F "$SEP" -v doc="$RULES_DOC" '
        BEGIN {
            while ((status = (getline text < doc)) > 0) {
                if (text ~ /^###? /) { id = substr(text, 5); field = "" }
                else if (text ~ /^\*\*(Fix|Not):\*\* /) { field = substr(text, 3, 3); text = substr(text, 10) }
                else if (text ~ /^(\*\*|```|$)/) field = ""
                if (field == "") continue
                said[id, field] = said[id, field] ((id, field) in begun ? " " : "") text
                begun[id, field] = 1
            }
            if (status < 0) print "cannot read " doc > "/dev/stderr"
        }
        {
            if (!(($3, "Fix") in begun) || !(($3, "Not") in begun)) {
                print "docs/rules.md has no Fix and Not for " $3 > "/dev/stderr"
                failed = 2
                next
            }
            fix = said[$3, "Fix"]; wrong = said[$3, "Not"]
            sub(/\.$/, "", fix); sub(/\.$/, "", wrong)
            printf "%s:%s  %s: %s. Fix: %s. Not: %s. See docs/rules.md#%s\n", $1, $2, $3, $4, fix, wrong, tolower($3)
        }
        END { exit failed }'
}
