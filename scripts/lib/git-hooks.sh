#!/usr/bin/env bash
# Rule B3 (docs/rules.md#b3): fail unless the prek hooks of .pre-commit-config.yaml are installed
# in the repository of the current folder. scripts/check.sh runs it before its checks.
set -euo pipefail

# shellcheck source=scripts/lib/common.sh
. "$(dirname "${BASH_SOURCE[0]}")/common.sh"

# prek registers its hooks in git's config, or writes files where git is too old for that.
installed() {
    git config --get "hook.prek-managed-$1.command" >/dev/null ||
        grep -qs prek "$(git rev-parse --git-path hooks)/$1"
}

for hook in pre-commit pre-push; do
    installed "$hook" || {
        echo ".pre-commit-config.yaml${SEP}1${SEP}B3${SEP}the $hook hook is not installed" | print_violations >&2
        exit 1
    }
done
