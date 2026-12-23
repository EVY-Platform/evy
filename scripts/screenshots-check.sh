#!/usr/bin/env bash
# Check that the screenshots target wrote every scene, none of them empty.
#
#   scripts/screenshots-check.sh <screenshots folder>
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 <screenshots folder>" >&2; exit 1; }
for name in empty streaming reply-elsewhere debug-open switching fullscreen-debug scheduling; do
    test -s "$1/$name.png" || { echo "Missing $1/$name.png" >&2; exit 1; }
done
