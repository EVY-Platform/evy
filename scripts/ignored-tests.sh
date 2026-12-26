#!/usr/bin/env bash
# Rule T2: every ignored test is run by a CI job or the pre-push hook, or is in scripts/manual-tests.json
# with the reason neither can run it. Builds the test binaries if they are not built.
#
#   scripts/ignored-tests.sh
#
# Both run ignored tests as a check of scripts/check.sh, whose function is one line:
#   check_<name>() { cargo nextest run ... --run-ignored only --profile <profile>; }
# The profile's `default-filter` in .config/nextest.toml selects them, and nextest itself says here
# which tests that is. The command may take --release, --locked, --workspace, -p <package>, --lib and
# --test <name>; another way to select tests on the command line fails, as this script would not see it. So does a
# workflow that runs ignored tests with a command of its own. scripts/lib/ci-checks.awk finds the
# checks the workflows run, and `scripts/pre-push.sh --list` names those of the hook.
#
# An entry of the list fails when no ignored test has its name, or when a job or the hook runs it.
set -euo pipefail
export LC_ALL=C

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"
cd "$ROOT"
MANUAL=scripts/manual-tests.json
CHECKS=scripts/check.sh

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
: >"$TMP/found"

# unrun <file:line> <what is wrong>
unrun() {
    echo "${1%:*}${SEP}${1##*:}${SEP}T2${SEP}$2" >>"$TMP/found"
}

# where <binary and test>: the file and line of its function.
where() {
    git grep -nE "fn ${1##*[ :]}\(" -- 'crates/*.rs' | head -n 1 | cut -d : -f 1,2 | grep . || echo "$MANUAL:1"
}

# list <file> <profile or empty>: nextest's list of the ignored tests.
list() {
    cargo nextest list --workspace --locked --run-ignored only --message-format json ${2:+--profile "$2"} >"$1"
}

workflows=(.github/workflows/*.y*ml)
awk -f scripts/lib/ci-checks.awk "${workflows[@]}" | cut -d "$SEP" -f 3 >"$TMP/checks"
scripts/pre-push.sh --list >>"$TMP/checks"

# The commands that run ignored tests: `file:line<TAB>check<TAB>its arguments`. Without a check, one
# this script cannot read.
awk -v checks="$CHECKS" '
    /^ *#/ || !/--(run-|include-)?ignored/ { next }
    {
        name = ""
        if (FILENAME == checks && match($0, /^check_[a-z0-9_]+\(\) \{ cargo nextest run .*; \}$/)) {
            name = $0; sub(/^check_/, "", name); sub(/\(.*$/, "", name); gsub(/_/, "-", name)
            sub(/^.* cargo nextest run /, ""); sub(/; \}$/, "")
        } else sub(/^ +/, "")
        print FILENAME ":" FNR "\t" name "\t" $0
    }' "$CHECKS" "${workflows[@]}" >"$TMP/commands"

# A list of its own: one with a profile has no tests of the binaries the profile leaves out whole.
list "$TMP/all.json" ""
jq -r '."rust-suites"[] | ."binary-id" as $id | .testcases | to_entries[] | select(.value.ignored) | $id + " " + .key' \
    "$TMP/all.json" | sort >"$TMP/ignored"

: >"$TMP/run"
while IFS= read -r command; do
    at=${command%%$'\t'*}
    command=${command#*$'\t'}
    name=${command%%$'\t'*}
    command=${command#*$'\t'}
    profile="" package="" targets="" unknown=""
    if [ -n "$name" ]; then
        # A check that neither runs counts for nothing: its tests are reported below.
        grep -qxF -- "$name" "$TMP/checks" || continue
        read -ra words <<<"$command"
    else
        words=()
        unknown=" $command"
    fi
    i=0
    while [ "$i" -lt "${#words[@]}" ]; do
        case "${words[i]}" in
            --profile) i=$((i + 1)) && profile=${words[i]:-} ;;
            -p) i=$((i + 1)) && package=${words[i]:-} ;;
            --run-ignored)
                i=$((i + 1))
                [ "${words[i]:-}" = only ] || unknown="$unknown --run-ignored without only"
                ;;
            --lib) targets="$targets lib" ;;
            --test) i=$((i + 1)) && targets="$targets test/${words[i]:-}" ;;
            --release | --locked | --workspace) ;;
            *) unknown="$unknown ${words[i]}" ;;
        esac
        i=$((i + 1))
    done
    [ -z "$name" ] || [ -n "$profile" ] || unknown="$unknown no --profile"
    if [ -n "$unknown" ]; then
        unrun "$at" "this runs ignored tests in a way scripts/ignored-tests.sh cannot read (${unknown# }); select them with a profile of .config/nextest.toml, in a check of $CHECKS written on one line"
        continue
    fi
    list "$TMP/profile.json" "$profile"
    jq -r --arg package "$package" --arg targets "$targets" '($targets | split(" ") | map(select(. != ""))) as $targets
        | ."rust-suites"[]
        | select($package == "" or ."package-name" == $package)
        | select($targets == [] or ((if .kind == "lib" then "lib" else .kind + "/" + ."binary-name" end) | IN($targets[])))
        | ."binary-id" as $id | .testcases | to_entries[]
        | select(.value.ignored and .value."filter-match".status == "matches") | $id + " " + .key' \
        "$TMP/profile.json" | sort >"$TMP/selected"
    echo "$name (profile $profile): $(awk 'END { print NR }' "$TMP/selected") ignored tests"
    cat "$TMP/selected" >>"$TMP/run"
done <"$TMP/commands"
sort -u -o "$TMP/run" "$TMP/run"

jq -er 'to_entries[] | select((.value | type) != "string" or (.value | length) < 20) | .key' "$MANUAL" >"$TMP/unexplained" || true
jq -r 'keys[]' "$MANUAL" | sort >"$TMP/manual"
echo "$MANUAL: $(awk 'END { print NR }' "$TMP/manual") tests run by hand"

while IFS= read -r name; do
    unrun "$(where "$name")" "neither a CI job nor the pre-push hook runs the ignored test \"$name\"; $MANUAL is only for what neither can run"
done < <(sort -u "$TMP/run" "$TMP/manual" | comm -23 "$TMP/ignored" -)
while IFS= read -r name; do
    unrun "$MANUAL:1" "no ignored test is called \"$name\"; delete the entry, or give it the test's new name"
done < <(comm -23 "$TMP/manual" "$TMP/ignored")
while IFS= read -r name; do
    unrun "$MANUAL:1" "a CI job or the pre-push hook runs \"$name\"; delete the entry and leave the test where it is"
done < <(comm -12 "$TMP/manual" "$TMP/run")
while IFS= read -r name; do
    unrun "$MANUAL:1" "\"$name\" has no reason; say what it needs that no runner and not every developer's computer has"
done <"$TMP/unexplained"

[ -s "$TMP/found" ] || exit 0
print_violations <"$TMP/found" >&2
exit 1
