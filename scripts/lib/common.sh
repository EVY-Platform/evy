# Shared by rules.sh, layers.sh, ignored-tests.sh, stress-changed.sh and mutants-changed.sh, which
# source it.
# shellcheck shell=bash

# What a test file is under crates/: rule T3 lets none of them read the environment, and T6 repeats
# those that change. The inline test modules are found by scripts/lib/test-modules.awk. Exported, as
# scripts/lib/rules.awk reads it too.
export TEST_FILE='^crates/(test-support|[^/]+/tests)/|/tests([.]rs$|/)'

fail() {
    echo "$(basename "$0" .sh): $*" >&2
    exit 1
}

# matching <command...>: a search that may find nothing (exit status 1). Any other failure fails.
matching() {
    "$@" || [ $? = 1 ]
}

# merge_base <ref or empty>: the commit to compare with. Without a ref, scripts/lib/base-branch.sh
# finds the branch. Runs in the root of the repository.
merge_base() {
    local base=$1
    [ -n "$base" ] || base=$(scripts/lib/base-branch.sh) || exit 1
    git merge-base "$base" HEAD || fail "no merge base with the base branch"
}

# violation <file:line> <id> <what is wrong> <the right fix> <the tempting wrong fix>
violation() {
    echo "$1  $2: $3. Fix: $4. Not: $5. See docs/rules.md#$(tr '[:upper:]' '[:lower:]' <<<"$2")"
}
