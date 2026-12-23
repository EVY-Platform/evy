#!/usr/bin/env bash
# PostToolUse hook: check the file the agent edited. Exit status 2 shows stderr to the agent; the
# edit itself stays. rules.sh leaves out files outside the repository and files git ignores.
set -euo pipefail

report() {
    echo "$*" >&2
    exit 2
}

command -v jq >/dev/null || report "after-edit hook: jq is not on PATH, so the edit was not checked."

# Edit and Write name the file `file_path`, NotebookEdit `notebook_path`.
path=$(jq -er '.tool_input | .file_path // .notebook_path') ||
    report "after-edit hook: the hook input names no file, so the edit was not checked."

cd "$CLAUDE_PROJECT_DIR"
output=$(scripts/rules.sh --files "$path" 2>&1) || report "$output"
