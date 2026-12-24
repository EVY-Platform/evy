#!/usr/bin/env bash
# Test scripts/ignored-tests.sh, scripts/stress-changed.sh and scripts/mutants-changed.sh on a
# throwaway repository, with a stand-in for cargo: which tests they select, and that they fail when
# they should. No build, no network.
#
#   scripts/test-gates-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# A git hook that runs this must not point it at the real repository.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX CARGO_TARGET_DIR EVY_BASE
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
REPO=$TMP/repo
export STUB=$TMP/stub
failures=0
tests=0

flunk() {
    echo "test-gates-test: $*" >&2
    failures=$((failures + 1))
}

commit() {
    git add -A
    git -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -qm "$1" --allow-empty
}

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
        cp "$STUB/missed.txt" target/mutants-report/mutants.out/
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
    "$REPO"/crates/{a,test-support}/src "$REPO"/crates/a/{src/engine/deep,src/bin/tool,tests/engine,tests/support}
cd "$REPO"
git init -q -b main
cp "$ROOT"/scripts/{ignored-tests,stress-changed,mutants-changed}.sh scripts/
cp "$ROOT"/scripts/lib/{base-branch.sh,diff-lines.sh,source-lines.awk,test-modules.awk,changed-tests.awk} scripts/lib/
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
    crates/a/tests/support/live.rs >crates/a/tests/support/only.rs
echo 'pub(crate) mod live;' >crates/a/tests/support/mod.rs
echo 'mod support;' >crates/a/tests/engine.rs
printf '#[path = "support/only.rs"]\nmod only;\nconst F: &str = include_str!("../../../config/fixtures/store.json");\n' >crates/a/tests/store.rs
echo '{}' >config/fixtures/store.json
suites "a lib a a run,tests::t,engine::tests::t,engine::deep::t,!engine::tests::cost" \
    "a bin tool a::bin/tool tests::t" "a test engine a::engine turns::t,root" \
    "a test store a::store t" "a test live a::live !real" "support lib support support t"
commit start
git update-ref refs/remotes/origin/main HEAD
git symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/main
cp -R "$REPO" "$TMP/template"

fresh() {
    cd "$TMP"
    rm -rf "$REPO"
    cp -R "$TMP/template" "$REPO"
    cd "$REPO"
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
touches config/fixtures/store.json "(binary_id(=a::store))"
touches crates/test-support/src/lib.rs "" \
    "((binary_id(=support)) | (binary_id(=a) | binary_id(=a::bin/tool) | binary_id(=a::engine) | binary_id(=a::live) | binary_id(=a::store)))"
touches crates/a/src/lib.rs ""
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
grep -qE '  T6: .+ Fix: .+ Not: .+ See docs/rules\.md#t6$' "$TMP/out" || flunk "T6 has the wrong message"

fresh
echo '// changed' >>crates/a/tests/live.rs
git add -A
stress || flunk "an ignored test failed: $(cat "$TMP/out")"
grep -q 'live.rs: 0 tests to repeat, 1 that this run cannot start' "$TMP/out" || flunk "a test left out is not reported"
[ ! -s "$STUB/ran" ] || flunk "an ignored test ran without a profile"
suites "a test live a::live @real"
stress --profile live || flunk "the live run failed: $(cat "$TMP/out")"
ran "a live test" '--profile live --run-ignored only --stress-count 3 '
echo 7 >"$STUB/count"
stress --profile live || flunk "the live run failed"
ran "many live tests" '--stress-count 1 '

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
    if grep '  T2: ' "$TMP/out" | grep -vE '^[^ :]+:[0-9]+  T2: .+\. Fix: .+\. Not: .+\. See docs/rules\.md#t2$'; then
        flunk "$what: a line has the wrong shape"
    fi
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
mutants || flunk "a mutant that only timed out failed: $(cat "$TMP/out")"
# cargo-mutants ends with 3 as well when others were missed.
for status in 3:1 2:1 4:1; do
    tests=$((tests + 1))
    echo "${status%:*}" >"$STUB/status"
    echo 'crates/a/src/engine.rs:7:9: replace == with != in a' >"$STUB/missed.txt"
    got=0
    mutants || got=$?
    [ "$got" = "${status#*:}" ] || flunk "cargo-mutants' status ${status%:*} gives $got"
    if [ "${status%:*}" != 4 ]; then
        grep -qE '^crates/a/src/engine\.rs:7  T5: .*replace == with != in a\. Fix: .+\. Not: .+\. See docs/rules\.md#t5$' "$TMP/out" ||
            flunk "T5 has the wrong message: $(cat "$TMP/out")"
    fi
done

[ "$failures" = 0 ] || {
    echo "test-gates-test: $failures failures" >&2
    exit 1
}
echo "test-gates-test: $tests tests passed with $(awk --version 2>&1 | sed -n 1p)"
