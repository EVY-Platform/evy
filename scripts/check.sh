#!/usr/bin/env bash
# Run the code-quality checks CI runs, in parallel where they do not share a Cargo build, and
# print one line per check: passed or failed, how many warnings, and where its log is.
#
#   scripts/check.sh [--changed] [--base <ref>]
#
# Logs and results go to target/check under the repository root. The coverage report
# is target/llvm-cov/html/index.html. The exit status is 1 when a check failed or did not run.
#
# --changed also checks what this branch changes: the coverage of its lines (diff-cover), its tests, run
# again and again (stress), and its lines in the files .cargo/mutants.toml names, each broken in turn (mutants).
#
# Those and the rules compare with <ref>, as CI does with the pull request's base. By default it is what
# scripts/lib/base-branch.sh finds: $EVY_BASE, the branch this one is stacked on, or the remote's
# default branch.
#
# Tools on PATH are used as installed: CI installs the versions scripts/versions.env names.
# A missing tool, a failed download or git hooks that are not installed (`prek install`) are errors:
# no check is skipped.

# The check functions are passed to run() by name, which shellcheck cannot follow.
# shellcheck disable=SC2329
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
OUT=$ROOT/target/check
VENV=$ROOT/training/permissions/artifacts/venv

fail() {
    echo "check: $*" >&2
    exit 1
}

# Run one check: output to its log, result to its status file. Never stops the script, so the
# checks after it still run. `set -e` applies inside the check (it would not under `if` or `||`).
run() {
    local name=$1 status
    shift
    set +e
    (
        set -e
        cd "$ROOT"
        "$@"
    ) >"$OUT/$name.log" 2>&1
    status=$?
    set -e
    if [ "$status" = 0 ]; then
        echo pass >"$OUT/$name.status"
    else
        echo fail >"$OUT/$name.status"
    fi
    echo "  $(cat "$OUT/$name.status")  $name"
}

passed() {
    [ "$(cat "$OUT/$1.status" 2>/dev/null)" = pass ]
}

rules() {
    scripts/rules-test.sh
    scripts/rules.sh --all --base "$base"
}

layers() {
    scripts/layers-test.sh
    scripts/layers.sh
}

python_env() {
    [ -x "$VENV/bin/python" ] || uv venv --python "$PYTHON_VERSION" "$VENV"
    uv pip install --python "$VENV/bin/python" --require-hashes \
        -r training/permissions/requirements.lock -r training/permissions/requirements-dev.lock
}

screenshots() {
    cargo llvm-cov --no-report test --workspace --locked --test screenshots
}

# The tests run once, instrumented; the two later steps add to and read the same profiles.
tests() {
    cargo llvm-cov clean --workspace
    cargo llvm-cov --no-report nextest --workspace --locked --no-fail-fast
}

coverage() {
    cargo llvm-cov report --html --ignore-filename-regex "$COVERAGE_IGNORE"
    cargo llvm-cov report --fail-under-lines "$COVERAGE_FLOOR" \
        --ignore-filename-regex "$COVERAGE_IGNORE"
}

diff_cover() {
    cargo llvm-cov report --lcov --output-path "$OUT/lcov.info" \
        --ignore-filename-regex "$COVERAGE_IGNORE"
    scripts/changed-lines.sh "$OUT/lcov.info" "$base"
}

# No Cargo build: every check at once. `rules` checks every file, so prek leaves its hook out.
group_quick() {
    run prek env SKIP=rules prek run --all-files --show-diff-on-failure &
    run rules rules &
    run layers layers &
    run test-gates scripts/test-gates-test.sh &
    run deny cargo deny --locked check &
    run audit-pins scripts/audit-pins.sh "$OUT/audit-pins" &
    run pi-hook scripts/pi-hook-check.sh "$OUT/pi-hook" &
    run python-env python_env
    if passed python-env; then
        run python-tests scripts/python-tests.sh "$VENV"
    fi
    wait
}

# Cargo's own target directory: one command at a time.
group_build() {
    run clippy scripts/clippy.sh
    run doctests cargo test --workspace --locked --doc
    run shear cargo shear --locked
    run shipped scripts/shipped-check.sh
    run docs cargo doc --workspace --no-deps --locked
    run ignored-tests scripts/ignored-tests.sh
    if [ "$changed" = 1 ]; then run stress scripts/stress-changed.sh --base "$base"; fi
    if [ "$changed" = 1 ]; then run mutants scripts/mutants-changed.sh --base "$base"; fi
}

# cargo-llvm-cov's target directory (target/llvm-cov-target), beside the group above.
group_coverage() {
    run tests tests
    run screenshots screenshots
    run coverage coverage
    if [ "$changed" = 1 ]; then run diff-cover diff_cover; fi
}

changed=0
while [ $# -gt 0 ]; do
    case "$1" in
        --changed) changed=1 ;;
        --base)
            [ $# -gt 1 ] || fail "usage: $0 [--changed] [--base <ref>]"
            EVY_BASE=$2
            shift
            ;;
        *) fail "usage: $0 [--changed] [--base <ref>]" ;;
    esac
    shift
done

# The name of every `run <name> <command>` line above, to report one that did not run.
checks=$(sed -nE 's/^ +(.*then )?run ([a-z-]+) .*/\2/p' "$ROOT/scripts/check.sh")
tools="cargo prek cargo-nextest cargo-llvm-cov cargo-shear cargo-deny uv jq npm"
if [ "$changed" = 0 ]; then checks=$(grep -vxE 'diff-cover|stress|mutants' <<<"$checks"); else tools="$tools cargo-mutants"; fi

missing=""
for tool in $tools; do
    command -v "$tool" >/dev/null || missing="$missing $tool"
done
[ -z "$missing" ] || fail "not on PATH:$missing"

# shellcheck source=scripts/versions.env
. "$ROOT/scripts/versions.env"

cd "$ROOT"
base=$(EVY_BASE=${EVY_BASE:-} scripts/lib/base-branch.sh)

scripts/lib/git-hooks.sh

scripts/fetch-classifier.sh

mkdir -p "$OUT"
rm -f "$OUT"/*.log "$OUT"/*.status
echo "check: comparing with $base, logs in $OUT"

group_quick &
group_build &
group_coverage &
wait

echo
failed=0
report() {
    local want=$1 name status warnings
    for name in $checks; do
        if passed "$name"; then
            status=pass
        elif [ -f "$OUT/$name.status" ]; then
            status=FAIL
        else
            status="NOT RUN"
        fi
        if [ "$status" = pass ]; then
            [ "$want" = pass ] || continue
        else
            [ "$want" = fail ] || continue
            failed=1
        fi
        warnings=0
        if [ -f "$OUT/$name.log" ]; then
            warnings=$(grep -cE '^(warning|warn:|npm warn)|[A-Za-z]Warning: ' "$OUT/$name.log" || true)
        fi
        printf '%-8s %-19s %3s warnings  %s\n' "$status" "$name" "$warnings" "target/check/$name.log"
    done
}
report fail
report pass

if passed coverage; then
    echo
    echo "line coverage $(awk '$1 == "TOTAL" { print $10 }' "$OUT/coverage.log" | tail -n 1)" \
        "(floor $COVERAGE_FLOOR%): target/llvm-cov/html/index.html"
fi
exit "$failed"
