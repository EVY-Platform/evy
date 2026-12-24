#!/usr/bin/env bash
# Print the ref that check.sh and rules.sh compare the current branch with. No network, so run
# `git fetch` when the remote has moved. It is the first of these that there is:
#
#   1. $EVY_BASE.
#   2. For a stacked branch, the branch of origin it is built on: the nearest one whose last commit
#      is in this branch and not in the default branch. A branch that holds this branch's own pushed
#      commits is the branch itself, or one stacked on it, and is left out.
#   3. The remote's default branch.
#
# A base that got commits this branch does not have is not found by 2: merge it in, or set EVY_BASE.
set -euo pipefail

if [ -n "${EVY_BASE:-}" ]; then
    git rev-parse --verify --quiet --end-of-options "$EVY_BASE^{commit}" >/dev/null || {
        echo "EVY_BASE is not a commit: $EVY_BASE" >&2
        exit 1
    }
    echo "$EVY_BASE"
    exit 0
fi

base=$(git symbolic-ref --short refs/remotes/origin/HEAD) || {
    echo "the remote's default branch is unknown; run: git remote set-head origin --auto" >&2
    exit 1
}

# Without a branch, as in a rebase, the commit itself stands for what was pushed.
own=()
if ! branch=$(git symbolic-ref --quiet --short HEAD); then
    own=(--no-contains HEAD)
elif git show-ref --verify --quiet "refs/remotes/origin/$branch"; then
    own=(--no-contains "refs/remotes/origin/$branch")
fi

stacked_on=$(git for-each-ref --format='%(refname:short)' --merged HEAD --no-merged "$base" \
    ${own[@]+"${own[@]}"} refs/remotes/origin)
nearest=""
while IFS= read -r ref; do
    [ -n "$ref" ] || continue
    distance=$(git rev-list --count "$ref..HEAD")
    if [ -z "$nearest" ] || [ "$distance" -lt "$nearest" ]; then
        nearest=$distance
        base=$ref
    fi
done <<<"$stacked_on"
echo "$base"
