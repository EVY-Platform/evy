#!/usr/bin/env bash
# Print the groups of checks a branch affects, one a line. ci.yml skips the jobs of the others, and so
# does scripts/pre-push.sh with its checks.
#
#   scripts/lib/affected.sh                  the groups with a path the branch changes
#   scripts/lib/affected.sh --all            every group
#   scripts/lib/affected.sh --paths <group>  the paths of one, as git pathspecs
#
# What differs from the merge base with the branch scripts/lib/base-branch.sh finds counts, staged or
# not. A new file counts once git knows it (`git add`). A diff that fails fails this script, so that a
# check is never left out for it.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
# shellcheck source=scripts/lib/common.sh
. scripts/lib/common.sh

# A group, then everything its checks build or read.
#   rust        the host's tests read every script and training source (constant_policy.rs and
#               configuration.rs), and the training data the permission rules are compared with
#   python      the training scripts call a binary of the host, which has the runtimes' hooks in it
#   live        the live tests build the host, never the desktop
#   classifier  what the classifier is made of
PATHS="
rust        crates config runtimes scripts training Cargo.toml Cargo.lock clippy.toml rust-toolchain.toml .config/nextest.toml .env.example .github
python      crates/evy-host crates/evy-contracts config runtimes training Cargo.toml Cargo.lock rust-toolchain.toml scripts/python-tests.sh scripts/check.sh scripts/versions.env .github
live        crates :!crates/evy-desktop config runtimes Cargo.toml Cargo.lock rust-toolchain.toml .config/nextest.toml scripts/check.sh scripts/fetch-classifier.sh scripts/latest-runtimes.sh .github
classifier  Cargo.lock training/permissions/experiment.json crates/evy-host/src/engine/classifier.rs crates/evy-host/src/engine/classifier config/classifier config/contracts/permission-*.json
"

usage() {
    fail "usage: $0 [--all | --paths <group>]"
}

groups() {
    awk 'NF { print $1 }' <<<"$PATHS"
}

paths_of() {
    awk -v group="$1" '$1 == group { for (i = 2; i <= NF; i++) print $i }' <<<"$PATHS"
}

case "$#:${1:-}" in
    0:) ;;
    1:--all)
        groups
        exit 0
        ;;
    2:--paths)
        paths_of "$2" | grep . || fail "no group is called \"$2\""
        exit 0
        ;;
    *) usage ;;
esac

base=$(merge_base)
for group in $(groups); do
    paths=()
    while IFS= read -r path; do paths+=("$path"); done < <(paths_of "$group")
    changed=$(git diff --name-only --no-renames --no-ext-diff "$base" -- "${paths[@]}")
    if [ -n "$changed" ]; then echo "$group"; fi
done
