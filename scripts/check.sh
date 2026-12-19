#!/usr/bin/env bash
# Run the code-quality checks CI runs, in parallel where they do not share a Cargo build, and
# print one line per check: passed or failed, how many warnings, and where its log is.
#
#   scripts/check.sh [--changed]
#
# Logs and results go to `check` in Cargo's target directory (target/check). The coverage report
# is target/llvm-cov/html/index.html. The exit status is 1 when a check failed or did not run.
#
# --changed also checks the lines this branch changes against the remote's default branch:
# coverage of those lines (diff-cover) and mutation testing (cargo-mutants, advisory). Mutation
# testing rewrites the checkout while it runs, so --changed needs every change committed.
#
# Tool versions and thresholds are read from .github/workflows/ci.yml, never repeated here.
# A missing tool or a failed download is an error: no check is skipped.

# The check functions are passed to run() by name, which shellcheck cannot follow.
# shellcheck disable=SC2329
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
CI=$ROOT/.github/workflows/ci.yml
OUT=$ROOT/target/check
VENV=$ROOT/training/permissions/artifacts/venv

fail() {
    echo "check: $*" >&2
    exit 1
}

# The value of the first `NAME: value` line in ci.yml, without surrounding quotes.
pin() {
    local value
    value=$(sed -n "s/^ *$1: *//p" "$CI" | sed -e 's/^"//' -e 's/"$//' -e 1q)
    [ -n "$value" ] || fail "$1 is not set in $CI"
    printf '%s\n' "$value"
}

# The first match of a pattern in ci.yml, for values that are part of a command there.
pin_match() {
    local value
    value=$(grep -o -- "$1" "$CI" | head -n 1 || true)
    [ -n "$value" ] || fail "nothing in $CI matches '$1'"
    printf '%s\n' "$value"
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

# ---------------------------------------------------------------- checks

python_env() {
    [ -x "$VENV/bin/python" ] || uv venv --python "$python_version" "$VENV"
    uv pip install --python "$VENV/bin/python" --require-hashes \
        -r training/permissions/requirements.lock -r training/permissions/requirements-dev.lock
}

# As EVY Permission tests does: no tests found and a skipped test both fail.
python_tests() {
    "$VENV/bin/python" - <<'PY'
import unittest

suite = unittest.defaultTestLoader.discover("training/permissions/tests")
result = unittest.TextTestRunner(verbosity=2).run(suite)
if not result.wasSuccessful() or result.testsRun == 0 or result.skipped:
    raise SystemExit(1)
PY
}

# The commands of the "Type-check the Pi gate" step in ci.yml, in target/check/pi-gate (never in
# runtimes/pi). Keep the compiler options the same as that step's.
pi_gate() {
    local work=$OUT/pi-gate pkg ver
    pkg=$(jq -er '.inputs.PI_PACKAGE' config/runtimes/pi/install.json)
    ver=$(jq -er '.inputs.PI_VERSION' config/runtimes/pi/install.json)
    mkdir -p "$work"
    cp runtimes/pi/evy-approval.ts "$work/"
    echo '{ "type": "module" }' >"$work/package.json"
    npm install --prefix "$work" --no-save --ignore-scripts --no-audit --no-fund \
        "$pkg@$ver" "typescript@$typescript_version" "@types/node@$types_node_version"
    cd "$work"
    node_modules/.bin/tsc --noEmit --strict --noUncheckedIndexedAccess --noImplicitReturns \
        --noImplicitOverride --noFallthroughCasesInSwitch --noUnusedLocals --noUnusedParameters \
        --erasableSyntaxOnly --verbatimModuleSyntax --target es2024 --module nodenext \
        --types node --skipLibCheck evy-approval.ts
}

docs() {
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
}

# The tests run once, instrumented; the two later steps add to and read the same profiles.
tests() {
    cargo llvm-cov clean --workspace
    cargo llvm-cov --no-report nextest --workspace --locked --no-fail-fast
}

coverage() {
    cargo llvm-cov report --html --ignore-filename-regex "$coverage_ignore"
    cargo llvm-cov report --fail-under-lines "$coverage_floor" \
        --ignore-filename-regex "$coverage_ignore"
}

diff_cover() {
    cargo llvm-cov report --lcov --output-path "$OUT/lcov.info" \
        --ignore-filename-regex "$coverage_ignore"
    uv tool run --from "$diff_cover_spec" diff-cover "$OUT/lcov.info" \
        --compare-branch "$base" --fail-under "$changed_floor"
}

# Advisory, as in CI: missed and timed-out mutants are listed and do not fail the check.
mutants() {
    local status=0
    git diff "$base...HEAD" -- ':(glob)crates/*/src/**/*.rs' >"$OUT/pr.diff"
    if [ ! -s "$OUT/pr.diff" ]; then
        echo "No Rust source changes to mutate."
        return 0
    fi
    cargo mutants --in-place --in-diff "$OUT/pr.diff" --test-tool nextest --cargo-arg=--locked \
        --output "$OUT" || status=$?
    case "$status" in
        0 | 2 | 3) return 0 ;;
        *) return "$status" ;;
    esac
}

# ---------------------------------------------------------------- groups

# No Cargo build: every check at once.
group_quick() {
    run prek prek run --all-files --show-diff-on-failure &
    run deny cargo deny --locked check &
    run pi-gate pi_gate &
    run python-env python_env
    if passed python-env; then
        run ty "$VENV/bin/ty" check training/permissions
        run python-tests python_tests
    fi
    wait
}

# Cargo's own target directory: one command at a time.
group_build() {
    run clippy cargo clippy --workspace --all-targets --locked -- -D warnings
    run clippy-screenshots cargo clippy --locked -p evy-desktop --test screenshots -- -D warnings
    run doctests cargo test --workspace --locked --doc
    run shear cargo shear --locked
    run docs docs
}

# cargo-llvm-cov's target directory (target/llvm-cov-target), beside the group above.
group_coverage() {
    run tests tests
    run screenshots cargo llvm-cov --no-report test --workspace --locked --test screenshots
    run coverage coverage
}

# ---------------------------------------------------------------- main

changed=0
while [ $# -gt 0 ]; do
    case "$1" in
        --changed) changed=1 ;;
        *) fail "usage: $0 [--changed]" ;;
    esac
    shift
done

checks="prek deny python-env ty python-tests pi-gate clippy clippy-screenshots doctests shear docs tests screenshots coverage"
tools="cargo prek cargo-nextest cargo-llvm-cov cargo-shear cargo-deny uv jq npm"
if [ "$changed" = 1 ]; then
    checks="$checks diff-cover mutants"
    tools="$tools cargo-mutants"
fi

missing=""
for tool in $tools; do
    command -v "$tool" >/dev/null || missing="$missing $tool"
done
[ -z "$missing" ] || fail "not on PATH:$missing"

typescript_version=$(pin TYPESCRIPT_VERSION)
types_node_version=$(pin TYPES_NODE_VERSION)
coverage_floor=$(pin COVERAGE_FLOOR)
coverage_ignore=$(pin COVERAGE_IGNORE)
python_version=$(pin_match 'python3\.[0-9]*')
python_version=${python_version#python}

cd "$ROOT"
if [ "$changed" = 1 ]; then
    diff_cover_spec=$(pin_match 'diff-cover==[0-9.]*')
    changed_floor=$(pin_match '--fail-under [0-9]*')
    changed_floor=${changed_floor#--fail-under }
    base=$(git symbolic-ref --short refs/remotes/origin/HEAD) ||
        fail "the remote's default branch is unknown; run: git remote set-head origin --auto"
    [ -z "$(git status --porcelain)" ] || fail "--changed needs every change committed"
fi

scripts/fetch-classifier.sh

mkdir -p "$OUT"
rm -f "$OUT"/*.log "$OUT"/*.status
echo "check: logs in $OUT"

group_quick &
group_build &
group_coverage &
wait

if [ "$changed" = 1 ]; then
    run diff-cover diff_cover
    run mutants mutants
fi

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
            warnings=$(grep -c '^warning' "$OUT/$name.log" || true)
        fi
        printf '%-8s %-19s %3s warnings  %s\n' "$status" "$name" "$warnings" "target/check/$name.log"
    done
}
report fail
report pass

if passed coverage; then
    echo
    echo "line coverage $(awk '$1 == "TOTAL" { print $10 }' "$OUT/coverage.log" | tail -n 1)" \
        "(floor $coverage_floor%): target/llvm-cov/html/index.html"
fi
if [ "$changed" = 1 ] && [ -d "$OUT/mutants.out" ]; then
    echo "mutants: target/check/mutants.out/missed.txt lists the ones no test caught"
fi
exit "$failed"
