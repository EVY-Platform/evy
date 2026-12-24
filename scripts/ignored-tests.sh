#!/usr/bin/env bash
# Rule T2: every ignored test is run by a CI job, or is in scripts/manual-tests.json with the reason
# no runner can run it. Builds the test binaries if they are not built.
#
#   scripts/ignored-tests.sh
#
# A CI job runs ignored tests with `cargo nextest run ... --run-ignored only --profile <name>`. The
# profile's `default-filter` in .config/nextest.toml selects them, and nextest itself says here which
# tests that is. The command may take --release, --locked, --workspace, -p <package> and --lib;
# another way to select tests on the command line fails, as this script would not see it.
#
# An entry of the list fails when no ignored test has its name, or when a job runs it.
set -euo pipefail
export LC_ALL=C

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"
cd "$ROOT"
MANUAL=scripts/manual-tests.json

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

failures=0
# unrun <file:line> <what is wrong> <the right fix> <the wrong one>
unrun() {
    violation "$1" T2 "$2" "$3" "$4" >&2
    failures=$((failures + 1))
}

# where <binary and test>: the file and line of its function.
where() {
    git grep -nE "fn ${1##*[ :]}\(" -- 'crates/*.rs' | head -n 1 | cut -d : -f 1,2 | grep . || echo "$MANUAL:1"
}

# list <file> <profile or empty>: nextest's list of the ignored tests.
list() {
    cargo nextest list --workspace --locked --run-ignored only --message-format json ${2:+--profile "$2"} >"$1"
}

# Each command of a workflow that runs ignored tests: `file:line<TAB>job<TAB>command`. A command goes
# on over lines that end with a backslash, and in a folded `run: >-` over the lines indented as deep.
awk '
    function flush() {
        if (command ~ /--run-ignored/ || command ~ /cargo test .*--(include-)?ignored/)
            print at "\t" job "\t" command
        command = ""
    }
    FNR == 1 { flush(); job = ""; folded = 0 }
    /^ *#/ { next }
    { match($0, /^ */); indent = RLENGTH }
    /^  [A-Za-z0-9_-]+:$/ { flush(); job = $1; sub(/:$/, "", job) }
    # A name from the matrix says less than the key of the job.
    /^    name: / && !/\$\{\{/ { job = substr($0, 11) }
    folded && indent > fold { command = command " " substr($0, indent + 1); next }
    { folded = 0 }
    continued { continued = /\\$/; sub(/\\$/, ""); command = command " " substr($0, indent + 1); next }
    { flush() }
    /run: >-?$/ { folded = 1; fold = indent; if ($0 ~ /^ *- /) fold += 2; at = FILENAME ":" FNR; next }
    /cargo (nextest run|test) / { at = FILENAME ":" FNR; command = $0; continued = sub(/\\$/, "", command) }
    END { flush() }
' .github/workflows/*.yml >"$TMP/commands"

list "$TMP/all.json" ""
jq -r '."rust-suites"[] | ."binary-id" as $id | .testcases | to_entries[] | select(.value.ignored) | $id + " " + .key' \
    "$TMP/all.json" | sort >"$TMP/ignored"

: >"$TMP/run"
while IFS=$'\t' read -r at job command; do
    profile="" package="" lib=0 unknown=""
    read -ra words <<<"$(sed -E 's/^.*cargo (nextest run|test)( |$)//' <<<"$command")"
    [[ "$command" == *"cargo nextest run"* ]] || unknown="cargo test"
    i=0
    while [ "$i" -lt "${#words[@]}" ]; do
        case "${words[i]}" in
            --profile) i=$((i + 1)) && profile=${words[i]:-} ;;
            -p) i=$((i + 1)) && package=${words[i]:-} ;;
            --run-ignored)
                i=$((i + 1))
                [ "${words[i]:-}" = only ] || unknown="$unknown --run-ignored without only"
                ;;
            --lib) lib=1 ;;
            --release | --locked | --workspace) ;;
            *) unknown="$unknown ${words[i]}" ;;
        esac
        i=$((i + 1))
    done
    [ -n "$profile" ] || unknown="$unknown no --profile"
    if [ -n "$unknown" ]; then
        unrun "$at" "$job runs ignored tests in a way this check cannot read (${unknown# })" \
            "select them with a profile of .config/nextest.toml" "a second copy of the filter on the command line"
        continue
    fi
    list "$TMP/profile.json" "$profile"
    jq -r --arg package "$package" --argjson lib "$lib" '."rust-suites"[]
        | select(($package == "" or ."package-name" == $package) and ($lib == 0 or .kind == "lib"))
        | ."binary-id" as $id | .testcases | to_entries[]
        | select(.value.ignored and .value."filter-match".status == "matches") | $id + " " + .key' \
        "$TMP/profile.json" | sort >"$TMP/selected"
    echo "$job (profile $profile): $(awk 'END { print NR }' "$TMP/selected") ignored tests"
    cat "$TMP/selected" >>"$TMP/run"
done <"$TMP/commands"
sort -u -o "$TMP/run" "$TMP/run"

jq -er 'to_entries[] | select((.value | type) != "string" or (.value | length) < 20) | .key' "$MANUAL" >"$TMP/unexplained" || true
jq -r 'keys[]' "$MANUAL" | sort >"$TMP/manual"
echo "$MANUAL: $(awk 'END { print NR }' "$TMP/manual") tests run by hand"

while IFS= read -r name; do
    unrun "$(where "$name")" "no CI job runs the ignored test \"$name\"" \
        "make it run by default, or select it in the profile of a job that has what it needs (.config/nextest.toml)" \
        "an entry in $MANUAL for a test a runner could run"
done < <(sort -u "$TMP/run" "$TMP/manual" | comm -23 "$TMP/ignored" -)
while IFS= read -r name; do
    unrun "$MANUAL:1" "no ignored test is called \"$name\"" "delete the entry, or give it the test's new name" \
        "keeping it for later"
done < <(comm -23 "$TMP/manual" "$TMP/ignored")
while IFS= read -r name; do
    unrun "$MANUAL:1" "a CI job runs \"$name\"" "delete the entry" "taking the test out of the job"
done < <(comm -12 "$TMP/manual" "$TMP/run")
while IFS= read -r name; do
    unrun "$MANUAL:1" "\"$name\" has no reason" "say what it needs that no runner has" "a filler reason"
done <"$TMP/unexplained"

[ "$failures" = 0 ]
