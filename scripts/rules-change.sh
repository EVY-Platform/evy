#!/usr/bin/env bash
# List what a pull request changes in the rules and their checks, and fail if there is anything.
# .github/workflows/rules-change.yml runs the base branch's copy of it on a pull request without the
# owner's `rules-change` label. What <head> holds is untrusted: it is only read, through git, and
# never checked out or run.
#
#   scripts/rules-change.sh --base <ref> --head <ref> [--allow-pin-bumps]
#
# Everything under scripts/, .github/ and .claude/ and every file in the root counts, so a new check
# is protected from the start; so do docs/rules.md, the one test file that may read the environment and
# the settings of a lint or test tool in any folder. The first two lines of the list below name what is
# exempt. A Cargo.toml counts only when its lint tables change or what makes cargo leave tests out, and
# scripts/versions.env only when a coverage setting does.
#
# --allow-pin-bumps is for the commits Dependabot made: it lets through a file under .github/,
# .pre-commit-config.yaml or rust-toolchain.toml whose only change is the commit and version of
# actions and hooks it already used, or the version of the toolchain.
set -euo pipefail
export LC_ALL=C

# Beside this script, so it is the base branch's copy too.
# shellcheck source=scripts/lib/common.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    fail "usage: $0 --base <ref> --head <ref> [--allow-pin-bumps]"
}

base="" head="" pins=0
while [ $# -gt 0 ]; do
    case "$1" in
        --base) base=${2:-} && shift ;;
        --head) head=${2:-} && shift ;;
        --allow-pin-bumps) pins=1 ;;
        *) usage ;;
    esac
    shift
done
[ -n "$base" ] && [ -n "$head" ] || usage
for ref in "$base" "$head"; do
    git rev-parse --verify --quiet --end-of-options "$ref^{commit}" >/dev/null || fail "not a commit: $ref"
done
base=$(git merge-base "$base" "$head") || fail "no merge base"
cd "$(git rev-parse --show-toplevel)"

exists() {
    git cat-file -e "$1:$2" 2>/dev/null
}

# The settings of a Cargo.toml that can hide a finding or a test: its lint tables and dotted `lints`
# keys; each target (`[lib]`, `[[test]]` and the like) that sets whether or how it is tested; and
# `autotests` and its kin. What stands before the first table counts whole, as each of these can be
# written inline there.
settings() {
    git cat-file blob "$1:$2" | awk '
        function flush() { if (kept) printf "%s", table; table = ""; target = kept = 0 }
        /^[ \t]*(#.*)?$/ { next }
        /^[ \t]*\[/ {
            flush()
            headed = 1
            inside = ($0 ~ /^[ \t]*\[+[ \t]*("?workspace"?[ \t]*\.[ \t]*)?"?lints"?[ \t]*[].]/)
            target = ($0 ~ /^[ \t]*\[+[ \t]*["\047]?(lib|bin|test|bench|example)["\047]?[ \t]*\]/)
        }
        target {
            table = table $0 "\n"
            if ($0 ~ /^[ \t]*["\047]?(required-features|test|doctest|harness)["\047]?[ \t]*=/) kept = 1
            next
        }
        !headed || inside || /^[ \t]*(workspace[ \t]*\.[ \t]*)?"?lints"?[ \t]*[.=]/ || /^[ \t]*["\047]?auto(lib|bins|tests|benches|examples)["\047]?[ \t]*=/
        END { flush() }
    '
}

# A new crate has to take the workspace's lints; a deleted one has none to weaken.
settings_changed() {
    exists "$head" "$1" || return 1
    local before=$'[lints]\nworkspace = true'
    if exists "$base" "$1"; then before=$(settings "$base" "$1"); fi
    [ "$before" != "$(settings "$head" "$1")" ]
}

floors() {
    if exists "$1" scripts/versions.env; then
        git cat-file blob "$1:scripts/versions.env" | { grep -E '(COVERAGE_FLOOR|CHANGED_LINES_FLOOR|COVERAGE_IGNORE)=' || true; }
    fi
}

# The file with each pinned commit and its version comment replaced. What is left, action and hook
# names included, must not differ.
without_pins() {
    git cat-file blob "$1:$2" | sed -E \
        -e 's/^channel = "[0-9]+(\.[0-9]+)*"$/channel = PIN/' \
        -e 's/^( *(- )?uses: [A-Za-z0-9_.\/-]+)@[0-9a-f]{40} # v[0-9][0-9A-Za-z.+-]*$/\1@PIN/' \
        -e 's/^( *rev: )[0-9a-f]{40}  # frozen: v?[0-9][0-9A-Za-z.+-]*$/\1PIN/'
}

pin_bump() {
    [ "$pins" = 1 ] && exists "$base" "$1" && exists "$head" "$1" &&
        [ "$(git ls-tree "$base" -- "$1" | cut -d ' ' -f 1)" = "$(git ls-tree "$head" -- "$1" | cut -d ' ' -f 1)" ] &&
        [ "$(without_pins "$base" "$1")" = "$(without_pins "$head" "$1")" ]
}

# A name is printed quoted, so it can neither break the list nor pass for a workflow command.
touched=""
touch_file() {
    touched+="  $(printf '%q' "$1")${2:-}"$'\n'
}

names=$(mktemp)
trap 'rm -f "$names"' EXIT
git diff -z --name-only --no-renames --no-ext-diff "$base" "$head" -- >"$names"
while IFS= read -r -d '' file; do
    case "$file" in
        README.md | Cargo.lock | .env.example | .gitignore) ;;
        scripts/dev-two-hosts.sh | scripts/fetch-classifier.sh) ;;
        Cargo.toml | */Cargo.toml)
            if settings_changed "$file"; then touch_file "$file" " (lint or test target settings)"; fi
            ;;
        scripts/versions.env)
            if [ "$(floors "$base")" != "$(floors "$head")" ]; then
                touch_file "$file" " (coverage settings)"
            fi
            ;;
        .github/* | .pre-commit-config.yaml | rust-toolchain.toml)
            if ! pin_bump "$file"; then touch_file "$file"; fi
            ;;
        # The one test file that may read the environment (T3).
        crates/test-support/src/environment.rs) touch_file "$file" ;;
        scripts/* | .claude/* | docs/rules.md) touch_file "$file" ;;
        */*)
            # A tool reads its settings from any folder above the file it checks.
            case "/$file" in
                */clippy.toml | */.clippy.toml | */rustfmt.toml | */.rustfmt.toml | */ruff.toml | \
                    */.ruff.toml | */biome.json | */biome.jsonc | */.cargo/config | \
                    */.cargo/config.toml | */.config/nextest.toml) touch_file "$file" ;;
            esac
            ;;
        *) touch_file "$file" ;;
    esac
done <"$names"

[ -n "$touched" ] || exit 0
cat <<END
This pull request changes the rules or their checks:

$touched
The \`rules-change\` label lets it through, and the owner decides on it. If the change is not meant,
revert it and fix the code the check points at. See docs/rules.md.
END
exit 1
