#!/usr/bin/env bash
# Run the code-quality checks CI runs, in parallel where they do not share a Cargo build, and
# print one line per check: passed or failed, how many warnings, and where its log is.
#
#   scripts/check.sh [--changed]
#   scripts/check.sh --only <name>... [--allow-increase]
#   scripts/check.sh --list
#
# Logs and results go to target/check under the repository root. The coverage report
# is target/llvm-cov/html/index.html. The exit status is 1 when a check failed or did not run.
#
# --changed also checks what this branch changes: the coverage of its lines (diff-cover) and its
# tests, run again and again (stress).
#
# Those and the rules compare with the branch scripts/lib/base-branch.sh finds, as CI does with the pull
# request's base: $EVY_BASE, the branch this one is stacked on, or the remote's default branch.
#
# --only runs the named checks one after the other, in the order given, with their output on stdout. It
# is how CI runs each of them (rule B2), so it asks only for what those checks need. The tests build
# as the environment says; with `coverage` or `diff-cover` among the names they build instrumented.
# --allow-increase goes to scripts/rules.sh.
#
# --list prints the names, those that only --changed runs included. The checks only CI or the pre-push
# hook (scripts/pre-push.sh) runs, which --only takes too, are left out: ONE_SIDED in scripts/rules.sh
# has the reasons.
#
# Tools on PATH are used as installed: CI installs the versions scripts/versions.env names.
# A missing tool, a failed download or git hooks that are not installed (`prek install`) are errors:
# no check is skipped.

# The check functions are called by a name made from the table, which shellcheck cannot follow.
# shellcheck disable=SC2329
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
OUT=$ROOT/target/check
VENV=$ROOT/training/permissions/artifacts/venv
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"

# Every check: its name, its group and what it needs. The check `a-b` is the function check_a_b.
# The groups run beside each other: those of `quick` all at once, those of another one by one.
#   python    share the training environment
#   build     share Cargo's own target directory, and only check the code
#   coverage  share target/llvm-cov-target, where the tests build instrumented
#   ci        only CI and --only run them
#   push      only scripts/pre-push.sh and --only run them (the live ones with --live), but CI repeats the
#             tests of live-install too
# A need is a command on PATH, or one of these:
#   @changed     it runs only with --changed
#   @base        it compares with the base branch
#   @classifier  the library scripts/fetch-classifier.sh downloads
#   @profiles    it reads what the instrumented tests wrote
CHECKS="
fmt              quick     cargo
prek             quick     prek
rules            quick     git @base
layers           quick     git jq
test-gates       quick     git jq
deny             quick     cargo-deny
advisories       quick     cargo-deny
audit-pins       quick     npm jq
pi-hook          quick     npm node jq
python-env       python
python-tests     python    cargo jq @classifier
clippy           build     cargo
shear            build     cargo-shear
shipped          build     cargo
docs             build     cargo
tests-host       coverage  cargo-nextest @classifier
tests-desktop    coverage  cargo-nextest
doctests         coverage  cargo
ignored-tests    coverage  cargo-nextest jq
screenshots      coverage  cargo
coverage         coverage  cargo-llvm-cov @profiles
diff-cover       coverage  cargo-llvm-cov @profiles @base @changed
stress           coverage  cargo-nextest jq @classifier @base @changed
live-install     ci        cargo-nextest @classifier
live-smoke       ci        cargo-nextest @classifier
live-scripted-1  push      cargo-nextest @classifier
live-scripted-2  push      cargo-nextest @classifier
live-scripted-3  push      cargo-nextest @classifier
live-stress      push      cargo-nextest jq @classifier @base
classifier-cost  push      cargo-nextest @classifier
"

check_fmt() {
    cargo fmt --all -- --check
}

# `fmt` and `rules` are checks of their own. CI leaves gitleaks out with SKIP, as it is a local hook.
check_prek() {
    SKIP="cargo-fmt,rules${SKIP:+,$SKIP}" prek run --all-files --show-diff-on-failure
}

# The self-tests report on stderr: what a check finds is all CI puts in the job's summary.
check_rules() {
    scripts/rules-test.sh >&2
    scripts/rules.sh --all ${allow_increase:+"$allow_increase"}
}

check_layers() {
    scripts/layers-test.sh >&2
    scripts/layers.sh
}

check_test_gates() { scripts/test-gates-test.sh; }

# --locked: fail rather than change Cargo.lock.
check_deny() { cargo deny --locked check licenses bans sources; }
check_advisories() { cargo deny --locked check advisories; }
check_audit_pins() { scripts/audit-pins.sh "$OUT/audit-pins"; }
check_pi_hook() { scripts/pi-hook-check.sh "$OUT/pi-hook"; }

# CI's runners have Python and no uv. Both install the same locked packages.
check_python_env() {
    local locked=(--require-hashes -r training/permissions/requirements.lock
        -r training/permissions/requirements-dev.lock)
    if command -v uv >/dev/null; then
        [ -x "$VENV/bin/python" ] || uv venv --python "$PYTHON_VERSION" "$VENV"
        uv pip install --python "$VENV/bin/python" "${locked[@]}"
    else
        [ -x "$VENV/bin/python" ] || "python$PYTHON_VERSION" -m venv "$VENV"
        "$VENV/bin/python" -m pip install "${locked[@]}"
    fi
}

check_python_tests() { scripts/python-tests.sh "$VENV"; }

check_clippy() { scripts/clippy.sh; }
check_doctests() { cargo test --workspace --locked --doc; }
check_shear() { cargo shear --locked; }
check_shipped() { scripts/shipped-check.sh; }
check_docs() { cargo doc --workspace --no-deps --locked; }

# Every crate of the workspace is in one of the two, which CI runs in jobs of their own: the host's
# tests do not wait for GPUI to build.
check_tests_host() { run_tests evy-host evy-contracts evy-test-support; }
check_tests_desktop() { run_tests evy-desktop; }

# builds_workspace: whether this run tests every crate. Cargo picks the dependencies' features for the
# packages a command names, and compiles EVY's crates again for each set. So such a run names the
# whole workspace each time, as the doctests and ignored-tests do, and builds it once.
builds_workspace() { has tests-host && has tests-desktop; }

# select_packages <package>...: sets `selection` to the options that build them.
select_packages() {
    local package
    selection=(--workspace)
    if builds_workspace; then return; fi
    selection=()
    for package in "$@"; do selection+=(-p "$package"); done
}

# run_tests <package>...
run_tests() {
    local package selection
    select_packages "$@"
    for package in "$@"; do selection+=(-E "package(=$package)"); done
    cargo nextest run --locked --no-fail-fast "${selection[@]}"
}

check_ignored_tests() { scripts/ignored-tests.sh; }
# By the packages tests-desktop names: Cargo then uses the crates that check built.
check_screenshots() {
    local selection
    select_packages evy-desktop
    cargo test --locked "${selection[@]}" --test screenshots
}

# Writes the report even when the floor fails.
check_coverage() {
    local status=0
    cargo llvm-cov report --fail-under-lines "$COVERAGE_FLOOR" \
        --ignore-filename-regex "$COVERAGE_IGNORE" || status=$?
    cargo llvm-cov report --html --output-dir target/llvm-cov --ignore-filename-regex "$COVERAGE_IGNORE" >&2
    return "$status"
}

# The paths in lcov.info are absolute; diff-cover maps them to the repository's.
check_diff_cover() {
    local status=0
    cargo llvm-cov report --lcov --output-path "$OUT/lcov.info" --ignore-filename-regex "$COVERAGE_IGNORE"
    scripts/changed-lines.sh "$OUT/lcov.info" "$EVY_BASE" --format "markdown:$OUT/diff-cover.md" >&2 || status=$?
    cat "$OUT/diff-cover.md"
    return "$status"
}

check_stress() { scripts/stress-changed.sh; }

# The ignored tests of the profiles in .config/nextest.toml, each on one line: scripts/ignored-tests.sh
# reads the command. A profile chooses what runs and not what is built: `--test` keeps CI from building
# the other test binaries.
check_live_install() { cargo nextest run --locked -p evy-host --test live_install --run-ignored only --profile live-install; }
check_live_smoke() { cargo nextest run --locked -p evy-host --test live_approvals --test live_browser --run-ignored only --profile live-smoke; }
check_live_scripted_1() { cargo nextest run --locked -p evy-host --run-ignored only --profile live-scripted-1; }
check_live_scripted_2() { cargo nextest run --locked -p evy-host --run-ignored only --profile live-scripted-2; }
check_live_scripted_3() { cargo nextest run --locked -p evy-host --run-ignored only --profile live-scripted-3; }
check_classifier_cost() { cargo nextest run --release --locked -p evy-host --test classifier_cost --run-ignored only --profile classifier-cost; }

# EVY_LIVE_PROFILE: the profile of the part that has just run.
check_live_stress() { scripts/stress-changed.sh --profile "${EVY_LIVE_PROFILE:?the nextest profile whose tests to repeat}"; }

# execute <name>: the check, in a shell of its own. `set -e` applies inside it, so do not call this
# under `if`, `!` or `||`.
execute() (
    set -e
    cd "$ROOT"
    "check_${1//-/_}"
)

# Run one check: output to its log, result to its status file. Never stops the script, so the
# checks after it still run.
run() {
    local name=$1 status
    set +e
    execute "$name" >"$OUT/$name.log" 2>&1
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

# names [<group>]: the checks of this run.
names() {
    awk -v group="${1:-}" 'group == "" || $2 == group { print $1 }' <<<"$rows"
}

# has <word>: whether this run has a check with that name, or one that needs it.
has() {
    grep -qwF -- "$1" <<<"$rows"
}

# From here on, cargo builds the workspace instrumented, unless the environment is set up for it. The
# setting is not CARGO_TARGET_DIR, as the tests would look for the classifier library there.
instrument() {
    local settings
    [ -z "${CARGO_LLVM_COV_SHOW_ENV:-}" ] || return 0
    export CARGO_BUILD_TARGET_DIR=$ROOT/target/llvm-cov-target
    settings=$(cargo llvm-cov show-env --sh)
    eval "$settings"
    if grep -qE '^tests-(host|desktop)$' <<<"$(names)"; then cargo llvm-cov clean --workspace; fi
}

in_order() {
    local name
    for name in $(names "$1"); do run "$name"; done
}

usage() {
    fail "usage: $0 [--changed] | --only <name>... [--allow-increase] | --list"
}

changed=0 list=0 allow_increase="" only=()
while [ $# -gt 0 ]; do
    case "$1" in
        --changed) changed=1 ;;
        --list) list=1 ;;
        --allow-increase) allow_increase=$1 ;;
        --only)
            [[ "${2:-}" =~ ^[a-z] ]] || usage
            while [[ "${2:-}" =~ ^[a-z] ]]; do
                only+=("$2")
                shift
            done
            ;;
        *) usage ;;
    esac
    shift
done

# rows: the lines of the table this run is about.
if [ "$list" = 1 ]; then
    rows=$(awk 'NF && $2 !~ /^(ci|push)$/' <<<"$CHECKS")
    names
    exit 0
elif [ "${#only[@]}" -gt 0 ]; then
    rows=$(awk -v only=" ${only[*]} " 'NF && index(only, " " $1 " ")' <<<"$CHECKS")
    for name in "${only[@]}"; do
        grep -qx -- "$name" <<<"$(names)" || fail "no check is called \"$name\""
    done
else
    [ -z "$allow_increase" ] || usage
    rows=$(awk -v changed="$changed" 'NF && $2 !~ /^(ci|push)$/ && (changed || !/ @changed( |$)/)' <<<"$CHECKS")
fi

tools=$(awk '{ for (i = 3; i <= NF; i++) if ($i !~ /^@/) print $i }' <<<"$rows" | sort -u)
# Without it, a run on a computer would find out only in the middle that some checks need it.
[ "${#only[@]}" -gt 0 ] || tools="$tools uv"
missing=""
for tool in $tools; do
    command -v "$tool" >/dev/null || missing="$missing $tool"
done
[ -z "$missing" ] || fail "not on PATH:$missing"

# shellcheck source=scripts/versions.env
. "$ROOT/scripts/versions.env"

cd "$ROOT"
if has @base; then
    EVY_BASE=$(scripts/lib/base-branch.sh)
    export EVY_BASE
fi
[ "${#only[@]}" -gt 0 ] || scripts/lib/git-hooks.sh
if has @classifier; then scripts/fetch-classifier.sh >&2; fi
mkdir -p "$OUT"

if [ "${#only[@]}" -gt 0 ]; then
    if has @profiles; then instrument >&2; fi
    failed=0
    for name in "${only[@]}"; do
        [ "${#only[@]}" = 1 ] || echo "check: $name" >&2
        set +e
        execute "$name"
        status=$?
        set -e
        if [ "$status" != 0 ]; then
            echo "check: $name failed" >&2
            failed=1
        fi
    done
    exit "$failed"
fi

rm -f "$OUT"/*.log "$OUT"/*.status
echo "check: comparing with $EVY_BASE, logs in $OUT"

for name in $(names quick); do run "$name" & done
in_order python &
in_order build &
{
    instrument >&2
    in_order coverage
} &
wait

echo
failed=0
report() {
    local want=$1 name status warnings
    for name in $(names); do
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
