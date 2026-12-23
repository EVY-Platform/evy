#!/usr/bin/env bash
# SessionStart hook: install the git hooks when they are missing. What it prints on stdout is added
# to the agent's context.
set -euo pipefail

cd "$CLAUDE_PROJECT_DIR"
if scripts/lib/git-hooks.sh 2>/dev/null; then exit 0; fi

if ! command -v prek >/dev/null; then
    echo "The git hooks are not installed and prek is not on PATH: install prek, then run 'prek install' (docs/rules.md#b3)."
    exit 0
fi

if output=$(prek install 2>&1); then
    echo "Installed the git hooks with prek (docs/rules.md#b3)."
else
    echo "The git hooks are not installed: 'prek install' failed (docs/rules.md#b3): $output"
fi
