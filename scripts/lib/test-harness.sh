# Shared by the self-tests rules-test.sh, layers-test.sh and test-gates-test.sh, which source it. They
# work on a throwaway repository in $REPO; a git hook that runs one must not point it at the real one.
# shellcheck shell=bash

set -euo pipefail

unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX EVY_BASE CARGO_TARGET_DIR
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
REPO=$TMP/repo
failures=0
tests=0

flunk() {
    echo "$(basename "$0" .sh): $*" >&2
    failures=$((failures + 1))
}

commit() {
    git add -A
    git -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false \
        commit -qm "$1" --allow-empty
}

# Commits what $REPO holds as the remote's branch `main`; fresh_repo goes back to it.
save_template() {
    commit start
    git update-ref refs/remotes/origin/main HEAD
    git symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/main
    cp -R "$REPO" "$TMP/template"
}

fresh_repo() {
    cd "$TMP"
    rm -rf "$REPO"
    cp -R "$TMP/template" "$REPO"
    cd "$REPO"
}

# well_formed <what>: every line on stdin has the shape of a violation. Give it a file or `< <(...)`,
# as a pipe would lose the failure.
well_formed() {
    if grep -vE '^[^ :]+:[0-9]+  [A-Z][0-9]+: .+\. Fix: .+\. Not: .+\. See docs/rules\.md#[a-z][0-9]+$'; then
        flunk "$1: a line has the wrong shape"
    fi
}

# expect_violations <what> <"file:line id" lines, or empty> <command...>: it prints exactly these
# violations, on stdout and in their shape, and its exit status says whether there are any. What it
# printed stays in $TMP/out and $TMP/err.
expect_violations() {
    local what=$1 want=$2 got status=0
    shift 2
    tests=$((tests + 1))
    "$@" >"$TMP/out" 2>"$TMP/err" || status=$?
    got=$(sed -E 's/^([^ ]+)  ([A-Z][0-9]+): .*/\1 \2/' "$TMP/out")
    diff <(echo "$want") <(echo "$got") >&2 ||
        flunk "$what: expected the lines marked <, got the ones marked > $(cat "$TMP/err")"
    [ "$status" = "$([ -z "$want" ] && echo 0 || echo 1)" ] || flunk "$what: exit status $status"
    well_formed "$what" <"$TMP/out"
}

finish() {
    [ "$failures" = 0 ] || {
        echo "$(basename "$0" .sh): $failures failures" >&2
        exit 1
    }
    echo "$(basename "$0" .sh): $tests tests passed with $(awk --version 2>&1 | sed -n 1p)"
}
