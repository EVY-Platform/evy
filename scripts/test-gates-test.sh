#!/usr/bin/env bash
# Test scripts/ignored-tests.sh, scripts/stress-changed.sh and scripts/mutants-changed.sh on a
# throwaway repository, with a stand-in for cargo: which tests they select, and that they fail when
# they should. No build, no network.
#
#   scripts/test-gates-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/test-harness.sh
. "$ROOT/scripts/lib/test-harness.sh"
export STUB=$TMP/stub

# The stand-in: `nextest list` prints the tests, `nextest run` and `mutants` write their arguments
# down and end as $STUB/status says. With -E it lists $STUB/count tests.
mkdir -p "$STUB" "$TMP/bin"
cat >"$TMP/bin/cargo" <<'END'
#!/usr/bin/env bash
case "$1 $2" in
    "nextest list")
        case " $* " in
            *" -E "*)
                jq -n --argjson n "$(cat "$STUB/count")" \
                    '{"rust-suites": {a: {testcases: ([range($n) | {("t\(.)"): {"filter-match": {status: "matches"}}}] | add // {})}}}' ;;
            *) cat "$STUB/tests.json" ;;
        esac
        ;;
    "nextest run") echo "$*" >>"$STUB/ran" && exit "$(cat "$STUB/status")" ;;
    "mutants --in-diff")
        echo "$*" >>"$STUB/ran"
        mkdir -p target/mutants-report/mutants.out
        [ ! -e "$STUB/missed.txt" ] || cp "$STUB/missed.txt" "$STUB/timeout.txt" target/mutants-report/mutants.out/
        exit "$(cat "$STUB/status")"
        ;;
    *) exit 99 ;;
esac
END
chmod +x "$TMP/bin/cargo"
export PATH=$TMP/bin:$PATH

# suites <"package kind binary id ignored-by-the-profile test,test..."...>: what `nextest list` prints.
# A test whose name starts with `!` is ignored, one with `@` is ignored and the profile selects it.
suites() {
    printf '%s\n' "$@" | jq -Rn '[inputs | split(" ") as [$package, $kind, $name, $id, $tests]
        | {key: $id, value: {"package-name": $package, "binary-name": $name, "binary-id": $id, kind: $kind,
            testcases: ($tests | split(",") | map({key: ltrimstr("!") | ltrimstr("@"),
                value: {ignored: test("^[!@]"), "filter-match": {status: (if startswith("@") then "matches" else "mismatch" end)}}})
                | from_entries)}}] | {"rust-suites": from_entries}' >"$STUB/tests.json"
}

mkdir -p "$REPO"/{scripts/lib,.config,.cargo,.github/workflows,config/fixtures} \
    "$REPO"/crates/{a,test-support}/src "$REPO"/crates/a/{src/engine/deep,src/bin/tool,tests/engine,tests/support,examples/bench}
cd "$REPO"
git init -q -b main
cp "$ROOT"/scripts/{ignored-tests,stress-changed,mutants-changed}.sh scripts/
cp "$ROOT"/scripts/lib/{common.sh,base-branch.sh,diff-lines.sh,source-lines.awk,test-modules.awk,changed-tests.awk} scripts/lib/
cat >.cargo/mutants.toml <<'END'
examine_globs = [
    "crates/a/src/engine.rs",
    "crates/a/src/engine/**/*.rs",
]
END
echo target >.gitignore
printf '[package]\nname = "a"\n\n[dev-dependencies]\nsupport.workspace = true\n' >crates/a/Cargo.toml
printf '[package]\nname = "support"\n' >crates/test-support/Cargo.toml
echo 'fn wait() {}' >crates/test-support/src/lib.rs
printf 'fn run() {}\n\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n' | tee crates/a/src/lib.rs crates/a/src/bin/tool/main.rs >crates/a/src/engine.rs
echo 'fn t() {}' | tee crates/a/src/engine/tests.rs crates/a/src/engine/deep/tests.rs crates/a/tests/engine/turns.rs \
    crates/a/tests/support/live.rs crates/a/src/contests.rs crates/a/examples/bench/cases.rs >crates/a/tests/support/only.rs
echo 'pub(crate) mod live;' >crates/a/tests/support/mod.rs
echo 'mod support;' >crates/a/tests/engine.rs
printf '#[path = "support/only.rs"]\nmod only;\n#[path = "../examples/bench/cases.rs"]\nmod cases;\nconst F: &str = include_str!("../../../config/fixtures/store.json");\n' >crates/a/tests/store.rs
echo '{}' >config/fixtures/store.json
suites "a lib a a run,tests::t,engine::tests::t,engine::deep::t,!engine::tests::cost" \
    "a bin tool a::bin/tool tests::t" "a test engine a::engine turns::t,root" \
    "a test store a::store t" "a test live a::live !real" "support lib support support t"
save_template

fresh() {
    fresh_repo
    echo 5 >"$STUB/count"
    echo 0 >"$STUB/status"
    : >"$STUB/ran"
}

# --- stress-changed.sh

# selects <file to change> <changed filter> [<shared filter>]
selects() {
    tests=$((tests + 1))
    local got
    scripts/stress-changed.sh --print >"$TMP/out" 2>&1 || flunk "$1: $(cat "$TMP/out")"
    got=$(sed -n 's/^  //p' "$TMP/out")
    [ "$got" = "$2${3:+${2:+$'\n'}$3}" ] || flunk "$1 selects: $(cat "$TMP/out")"
}
touches() {
    fresh
    echo '// changed' >>"$1"
    selects "$@"
}
lib_module() { echo "((binary_id(=a)) & test(/^$1::/))"; }

touches crates/a/src/engine/tests.rs "$(lib_module engine::tests)"
# Its tests are not where its path says, as with #[path].
touches crates/a/src/engine/deep/tests.rs "$(lib_module engine::deep)"
touches crates/a/tests/engine/turns.rs "((binary_id(=a::engine)) & test(/^turns::/))"
touches crates/a/tests/engine.rs "(binary_id(=a::engine))"
touches crates/a/tests/support/live.rs "" "((binary_id(=a::engine)))"
touches crates/a/tests/support/only.rs "" "((binary_id(=a::store)))"
touches crates/a/examples/bench/cases.rs "" "((binary_id(=a::store)))"
touches config/fixtures/store.json "(binary_id(=a::store))"
touches crates/test-support/src/lib.rs "" \
    "((binary_id(=support)) | (binary_id(=a) | binary_id(=a::bin/tool) | binary_id(=a::engine) | binary_id(=a::live) | binary_id(=a::store)))"
touches crates/a/src/lib.rs ""
touches crates/a/src/contests.rs ""
grep -q 'no test changed' "$TMP/out" || flunk "a change outside the tests is not reported: $(cat "$TMP/out")"

for file in lib:tests bin/tool/main:tests engine:engine::tests; do
    fresh
    sed 's/fn t() {}/fn t() { run() }/' "$TMP/template/crates/a/src/${file%%:*}.rs" >"crates/a/src/${file%%:*}.rs"
    id=a
    if [ "${file%%/*}" = bin ]; then id=a::bin/tool; fi
    selects "the inline module of $file" "((binary_id(=$id)) & test(/^${file#*:}::/))"
done

# On a branch stacked on another, only its own changes count, unless a base is named.
fresh
git checkout -q -b one
echo '// changed' >>crates/a/tests/store.rs
echo 'fn a() {}' >>crates/a/src/engine.rs
commit one
git update-ref refs/remotes/origin/one HEAD
git checkout -q -b two
echo '// changed' >>crates/a/tests/engine/turns.rs
own="((binary_id(=a::engine)) & test(/^turns::/))"
selects "a stacked branch" "$own"
[ "$(scripts/mutants-changed.sh --touched)" = false ] || flunk "mutants takes the changes of the branch below"
EVY_BASE=origin/main selects "a stacked branch with a base by name" "$own | (binary_id(=a::store))"
[ "$(EVY_BASE=origin/main scripts/mutants-changed.sh --touched)" = true ] || flunk "mutants ignores EVY_BASE"

# ran <what> <pattern>: what the script gave to `nextest run`.
ran() {
    tests=$((tests + 1))
    grep -qE -- "$2" "$STUB/ran" || flunk "$1: ran [$(cat "$STUB/ran")] $(cat "$TMP/out")"
}
stress() { scripts/stress-changed.sh "$@" >"$TMP/out" 2>&1; }

fresh
echo '// changed' >>crates/a/tests/engine/turns.rs
stress || flunk "a clean run failed"
ran "a few tests" '--stress-count 20 '
echo 400 >"$STUB/count"
stress || flunk "a clean run of many failed"
ran "many tests" '--stress-count 6 '
grep -q 'fewer than 20 times' "$TMP/out" || flunk "fewer runs are not reported"
echo 5000 >"$STUB/count"
stress || flunk "a clean run of all failed"
ran "very many tests" '--stress-count 3 '
echo 100 >"$STUB/status"
if stress; then flunk "a failing run passed"; fi
grep -qE '  T6: a test this branch adds or touches failed' "$TMP/out" || flunk "T6 has the wrong message"
well_formed "a failing run" < <(grep '  T6: ' "$TMP/out")

fresh
echo '// changed' >>crates/a/tests/live.rs
git add -A
stress || flunk "an ignored test failed: $(cat "$TMP/out")"
grep -q 'live.rs: 0 tests to repeat, 1 that this run cannot start' "$TMP/out" || flunk "a test left out is not reported"
[ ! -s "$STUB/ran" ] || flunk "an ignored test ran without a profile"
suites "a test live a::live @real"
stress --profile live || flunk "the live run failed: $(cat "$TMP/out")"
ran "a live test" '--profile live --run-ignored only --stress-count 3 '
echo 6 >"$STUB/count"
stress --profile live || flunk "the live run of six failed"
ran "as many live tests as are repeated" '--stress-count 3 '
echo 7 >"$STUB/count"
: >"$STUB/ran"
tests=$((tests + 1))
stress --profile live || flunk "the live run of seven failed"
[ ! -s "$STUB/ran" ] || flunk "too many live tests were repeated"
grep -q 'NOT REPEATED: 7 changed tests' "$TMP/out" || flunk "the skipped repeat is not reported: $(cat "$TMP/out")"

# A changed test file that selects no test.
untested() {
    tests=$((tests + 1))
    if stress; then flunk "$1 passed: $(cat "$TMP/out")"; fi
    grep -qE "^$2:1  T6: this changed test file selects no test" "$TMP/out" || flunk "$1: $(cat "$TMP/out")"
    well_formed "$1" < <(grep '  T6: ' "$TMP/out")
}
fresh
suites "a lib a a t"
echo 'fn t() {}' >crates/a/tests/gone.rs
git add -A
untested "a test binary nextest does not list" crates/a/tests/gone.rs
fresh
echo 'fn help() {}' >crates/a/tests/support/unused.rs
git add -A
untested "a support file no test takes in" crates/a/tests/support/unused.rs
fresh
sed 's|^NOT_LISTED=.*|NOT_LISTED="a/shots\|it draws"|' "$ROOT/scripts/stress-changed.sh" >scripts/stress-changed.sh
echo 'fn main() {}' >crates/a/tests/shots.rs
git add -A
tests=$((tests + 1))
stress || flunk "a file that is known to have no test failed: $(cat "$TMP/out")"
grep -q 'shots is not repeated: it draws' "$TMP/out" || flunk "the reason is not reported: $(cat "$TMP/out")"

# --- ignored-tests.sh

job() {
    mkdir -p .github/workflows
    printf 'jobs:\n  live:\n    name: Live\n    steps:\n      - name: Tests\n        run: %s\n' "$1" >.github/workflows/ci.yml
}
# ignored <what> <messages that must appear, one per line; none: it must pass>
ignored() {
    local what=$1 want=$2 status=0 line
    tests=$((tests + 1))
    scripts/ignored-tests.sh >"$TMP/out" 2>&1 || status=$?
    [ "$status" = "$([ -z "$want" ] && echo 0 || echo 1)" ] || flunk "$what: exit status $status: $(cat "$TMP/out")"
    [ "$(grep -c '  T2: ' "$TMP/out")" = "$(grep -c . <<<"$want")" ] || flunk "$what: $(cat "$TMP/out")"
    while IFS= read -r line; do
        grep -qF -- "$line" "$TMP/out" || flunk "$what: no \"$line\" in $(cat "$TMP/out")"
    done <<<"$want"
    well_formed "$what" < <(grep '  T2: ' "$TMP/out")
}
run='cargo nextest run --run-ignored only --profile live'

fresh
echo 'fn real() {}' >crates/a/tests/live.rs
git add -A
echo '{}' >scripts/manual-tests.json
suites "a lib a a t,!cost" "a test live a::live @real"
job "$run"
ignored "a test no job runs" 'the ignored test "a cost"'
echo '{"a cost": "It needs a machine that nobody else uses."}' >scripts/manual-tests.json
ignored "every test accounted for" ""
job "|
          $run \\
            --release"
ignored "a command over two lines" ""
job ">-
          cargo nextest run --locked
          --run-ignored only --profile live"
ignored "a folded command" ""
echo '{"a cost": "slow"}' >scripts/manual-tests.json
ignored "an entry without a reason" '"a cost" has no reason'
echo '{"a cost": "It needs a machine that nobody else uses.", "a gone": "It needs a machine that nobody else uses."}' >scripts/manual-tests.json
ignored "a stale entry" 'no ignored test is called "a gone"'
echo '{"a cost": "It needs a machine that nobody else uses.", "a::live real": "It needs a machine that nobody else uses."}' >scripts/manual-tests.json
ignored "an entry a job runs" 'a CI job runs "a::live real"'
echo '{"a cost": "It needs a machine that nobody else uses."}' >scripts/manual-tests.json
job "$run --lib"
ignored "a command that leaves the test's binary out" 'crates/a/tests/live.rs:1  T2: no CI job runs the ignored test "a::live real"'
job "$run -E 'test(real)'"
ignored "a filter on the command line" "Live runs ignored tests in a way this check cannot read (-E 'test(real)')
no CI job runs the ignored test \"a::live real\""
job "cargo test -- --ignored"
ignored "cargo test" "Live runs ignored tests in a way this check cannot read (cargo test -- --ignored no --profile)
no CI job runs the ignored test \"a::live real\""

# --- mutants-changed.sh

mutants() { scripts/mutants-changed.sh "$@" >"$TMP/out" 2>&1; }
# touched <what> <true or false>
touched() {
    tests=$((tests + 1))
    [ "$(scripts/mutants-changed.sh --touched)" = "$2" ] || flunk "mutants, $1: not $2"
}
fresh
: >"$STUB/missed.txt"
: >"$STUB/timeout.txt"
echo 'fn a() {}' >>crates/a/src/lib.rs
touched "a file no glob names" false
mutants || flunk "nothing to mutate failed"
[ ! -s "$STUB/ran" ] || flunk "cargo-mutants ran on nothing"
echo 'fn a() {}' >>crates/a/src/engine/deep/tests.rs
touched "a file below a glob" true
git checkout -q crates/a/src/engine
echo 'fn a() {}' >>crates/a/src/engine.rs
touched "a file a glob names" true
mutants --shard 1/3 || flunk "no missed mutant, but it failed: $(cat "$TMP/out")"
ran "a shard" '--in-diff .* --shard 1/3'
[ -d target/mutants ] || flunk "cargo-mutants does not build in target/mutants"
echo 3 >"$STUB/status"
echo 'crates/a/src/engine.rs:9:1: replace wait with ()' >"$STUB/timeout.txt"
mutants || flunk "a mutant that only timed out failed: $(cat "$TMP/out")"
grep -q '^  crates/a/src/engine.rs:9:1: replace wait' "$TMP/out" || flunk "a mutant that timed out is not named: $(cat "$TMP/out")"
# cargo-mutants ends with 3 as well when others were missed.
for status in 3:1 2:1 4:1; do
    tests=$((tests + 1))
    echo "${status%:*}" >"$STUB/status"
    echo 'crates/a/src/engine.rs:7:9: replace == with != in a' >"$STUB/missed.txt"
    got=0
    mutants || got=$?
    [ "$got" = "${status#*:}" ] || flunk "cargo-mutants' status ${status%:*} gives $got"
    if [ "${status%:*}" != 4 ]; then
        grep -qE '^crates/a/src/engine\.rs:7  T5: .*replace == with != in a\.' "$TMP/out" ||
            flunk "T5 has the wrong message: $(cat "$TMP/out")"
        well_formed "a missed mutant" < <(grep '  T5: ' "$TMP/out")
    fi
done

rm "$STUB/missed.txt"
echo 0 >"$STUB/status"
tests=$((tests + 1))
mutants || flunk "a run without a mutant read the report of the last one: $(cat "$TMP/out")"

finish
