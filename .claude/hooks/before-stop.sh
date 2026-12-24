#!/usr/bin/env bash
# Stop hook: exit status 2 keeps the agent working and shows it stderr. A stop that follows a
# blocked one is let through, so a failure the agent cannot fix does not loop.
set -euo pipefail

command -v jq >/dev/null || {
    # Without jq the loop guard cannot be read, so this must not block.
    echo "before-stop hook: jq is not on PATH, so nothing was checked." >&2
    exit 1
}
if jq -e '.stop_hook_active == true' >/dev/null; then exit 0; fi

cd "$CLAUDE_PROJECT_DIR"
failures=""
formatting=$(mktemp)
trap 'rm -f "$formatting"' EXIT

# -l names the files only: the whole diff can be thousands of lines.
cargo fmt --all -- --check -l >"$formatting" 2>&1 &

if ! output=$(scripts/rules.sh --staged 2>&1); then
    failures+="scripts/rules.sh --staged failed:"$'\n'"$output"$'\n'
fi
if ! wait $!; then
    failures+="cargo fmt --check failed (run: cargo fmt --all):"$'\n'"$(cat "$formatting")"$'\n'
fi

[ -z "$failures" ] || {
    printf '%s' "$failures" >&2
    exit 2
}
