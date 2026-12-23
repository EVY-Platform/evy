#!/usr/bin/env bash
# Check the coverage of the lines a branch adds or changes, with diff-cover.
#
#   scripts/changed-lines.sh <lcov file> <base branch> [diff-cover options]
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[ $# -ge 2 ] || { echo "usage: $0 <lcov file> <base branch> [diff-cover options]" >&2; exit 1; }
lcov=$1
base=$2
shift 2

# shellcheck source=scripts/versions.env
. "$ROOT/scripts/versions.env"
# shellcheck source=scripts/lib/python-tool.sh
. "$ROOT/scripts/lib/python-tool.sh"

python_tool diff-cover "$DIFF_COVER_VERSION" diff-cover "$lcov" --compare-branch "$base" \
    --fail-under "$CHANGED_LINES_FLOOR" "$@"
