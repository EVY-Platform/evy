#!/usr/bin/env bash
# Print the lines a diff adds, each as `path\034line`.
#
#   scripts/lib/diff-lines.sh <git diff arguments>
set -euo pipefail

git -c core.quotePath=false diff --unified=0 --no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/ "$@" |
    awk '
        body > 0 && /^[-+]/ { body--; next }
        /^\+\+\+ / { path = substr($0, 7); sub(/\t$/, "", path); next }
        /^@@ / {
            old = $2; new = $3
            if (split(old, o, ",") < 2) o[2] = 1
            if (split(new, n, ",") < 2) n[2] = 1
            body = o[2] + n[2]
            start = substr(n[1], 2)
            for (i = 0; i < n[2]; i++) print path "\034" start + i
        }'
