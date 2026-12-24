#!/usr/bin/env bash
# The fixture index: prints each place in the code that loads a file of config/fixtures, as
#   fixture\034source file\034line\034kind
# scripts/lib/fixture-readers.awk says what counts and what the kinds are.
#
#   scripts/lib/fixture-readers.sh [--cached | --untracked]
#
# Reads the tracked files as they are in the working tree; with --cached what is staged, and with
# --untracked the files git does not know yet as well. Runs in the root of the repository.
set -euo pipefail
export LC_ALL=C

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"

from=${1:-}
case "$from" in "" | --cached | --untracked) ;; *) fail "usage: $0 [--cached | --untracked]" ;; esac

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# rules-test.sh names the fixtures of its own throwaway repositories. A script comes first, as it may
# set the variable another file reads a folder of fixtures from.
matching git -c core.quotePath=false grep -l ${from:+"$from"} -i fixtures -- '*.rs' '*.py' '*.sh' '*.ts' '*.mjs' '*.js' \
    ':!scripts/rules-test.sh' >"$TMP/files"
{ matching grep '\.sh$' "$TMP/files" && matching grep -v '\.sh$' "$TMP/files"; } >"$TMP/sorted"
[ -s "$TMP/sorted" ] || exit 0
if [ "$from" = --cached ]; then
    git checkout-index --prefix="$TMP/staged/" --stdin <"$TMP/sorted"
    cd "$TMP/staged"
fi
sed 's|^|./|' "$TMP/sorted" | tr '\n' '\0' | xargs -0 awk -v changed=/dev/null \
    -f "$ROOT/scripts/lib/source-lines.awk" -f "$ROOT/scripts/lib/fixture-readers.awk"
