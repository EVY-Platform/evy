#!/usr/bin/env bash
# Print the remote's default branch, which check.sh and rules.sh compare a branch with.
set -euo pipefail

git symbolic-ref --short refs/remotes/origin/HEAD || {
    echo "the remote's default branch is unknown; run: git remote set-head origin --auto" >&2
    exit 1
}
