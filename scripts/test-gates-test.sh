#!/usr/bin/env bash
# Test scripts/ignored-tests.sh, scripts/stress-changed.sh, scripts/pre-push.sh and
# scripts/lib/affected.sh on a throwaway repository, with stand-ins for cargo and scripts/check.sh: what
# they select, and that they fail when they should. No build, no network.
#
#   scripts/test-gates-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/test-harness.sh
. "$ROOT/scripts/lib/test-harness.sh"
export STUB=$TMP/stub

# The stand-in: `nextest list` prints the tests, `nextest run` writes its arguments down and ends as
# $STUB/status says. As with the real one, a list with a profile has no tests of a binary in which the
# profile selects none.
mkdir -p "$STUB" "$TMP/bin"
cat >"$TMP/bin/cargo" <<'END'
#!/usr/bin/env bash
case "$1 $2" in
    "nextest list")
        case " $* " in
            *" --profile "*)
                jq '."rust-suites"[] |= if any(.testcases[]; ."filter-match".status == "matches") then . else .testcases = {} end' \
                    "$STUB/tests.json" ;;
            *) cat "$STUB/tests.json" ;;
        esac
        ;;
    "nextest run") echo "$*" >>"$STUB/ran" && exit "$(cat "$STUB/status")" ;;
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

mkdir -p "$REPO"/{scripts/lib,.config,docs,.github/workflows,config/fixtures} \
    "$REPO"/crates/{a,test-support}/src "$REPO"/crates/a/{src/engine/{deep,scores/tests},src/bin/tool,tests/engine,tests/support,examples/bench}
cd "$REPO"
git init -q -b main
cp "$ROOT"/scripts/{ignored-tests,stress-changed,pre-push}.sh scripts/
cp "$ROOT"/scripts/lib/{*.awk,common.sh,base-branch.sh,affected.sh,diff-lines.sh,fixture-readers.sh} scripts/lib/
cp "$ROOT/docs/rules.md" docs/
echo target >.gitignore
printf '[package]\nname = "a"\n\n[dev-dependencies]\nsupport.workspace = true\n' >crates/a/Cargo.toml
printf '[package]\nname = "support"\n' >crates/test-support/Cargo.toml
echo 'fn wait() {}' >crates/test-support/src/lib.rs
printf 'fn run() {}\n\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n' | tee crates/a/src/lib.rs crates/a/src/bin/tool/main.rs >crates/a/src/engine.rs
echo 'fn t() {}' | tee crates/a/src/engine/tests.rs crates/a/src/engine/deep/tests.rs crates/a/src/engine/scores/tests{,/replay}.rs crates/a/tests/engine/turns.rs \
    crates/a/tests/support/live.rs crates/a/src/contests.rs crates/a/examples/bench/cases.rs >crates/a/tests/support/only.rs
# As in evy-host: the module is beside `tests`, not in it.
printf '#[cfg(test)]\n#[path = "scores/tests/replay.rs"]\nmod replay;\n#[cfg(test)]\nmod tests;\n' >crates/a/src/engine/scores.rs
echo 'pub(crate) mod live;' >crates/a/tests/support/mod.rs
echo 'mod support;' >crates/a/tests/engine.rs
printf '#[path = "support/only.rs"]\nmod only;\n#[path = "../examples/bench/cases.rs"]\nmod cases;\nconst F: &str = include_str!("../../../config/fixtures/store.json");\n' >crates/a/tests/store.rs
echo '{}' >config/fixtures/store.json
suites "a lib a a run,tests::t,engine::tests::t,engine::deep::t,engine::scores::replay::t,engine::scores::tests::t,!engine::tests::cost" \
    "a bin tool a::bin/tool tests::t" "a test engine a::engine turns::t,root" \
    "a test store a::store t" "a test live a::live !real" "support lib support support t"
cp "$STUB/tests.json" "$STUB/all.json"
save_template

fresh() {
    fresh_repo
    cp "$STUB/all.json" "$STUB/tests.json"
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
# Its tests are not where its path says, and nothing says where.
touches crates/a/src/engine/deep/tests.rs "$(lib_module engine::deep)"
# A #[path] says where.
touches crates/a/src/engine/scores/tests/replay.rs "$(lib_module engine::scores::replay)"
touches crates/a/src/engine/scores/tests.rs "$(lib_module engine::scores::tests)"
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
EVY_BASE=origin/main selects "a stacked branch with a base by name" "$own | (binary_id(=a::store))"

# ran <what> <pattern>: what the script gave to `nextest run`.
ran() {
    tests=$((tests + 1))
    grep -qE -- "$2" "$STUB/ran" || flunk "$1: ran [$(cat "$STUB/ran")] $(cat "$TMP/out")"
}
# numbered <n> <name>: a list of this many tests, for `suites`.
numbered() { awk -v n="$1" -v name="$2" 'BEGIN { for (i = 1; i <= n; i++) printf "%s%s%d", (i > 1 ? "," : ""), name, i }'; }
stress() { scripts/stress-changed.sh "$@" >"$TMP/out" 2>&1; }

fresh
echo '// changed' >>crates/a/tests/engine/turns.rs
stress || flunk "a clean run failed"
ran "a few tests" '--stress-count 20 '
suites "a test engine a::engine $(numbered 400 turns::t)"
stress || flunk "a clean run of many failed"
ran "many tests" '--stress-count 6 '
grep -q 'fewer than 20 times' "$TMP/out" || flunk "fewer runs are not reported"
suites "a test engine a::engine $(numbered 5000 turns::t)"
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
suites "a test live a::live @real,!other"
stress --profile live || flunk "the live run failed: $(cat "$TMP/out")"
ran "a live test" '--profile live --run-ignored only --stress-count 3 '
suites "a test live a::live $(numbered 6 @t)"
stress --profile live || flunk "the live run of six failed"
ran "as many live tests as are repeated" '--stress-count 3 '
suites "a test live a::live $(numbered 7 @t)"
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

# job <the command of the check `live`>, which a workflow runs.
job() {
    echo "check_live() { $1; }" >scripts/check.sh
    workflow 'scripts/check.sh --only live'
}
# hook <name>: a pre-push hook that runs this check.
hook() { echo "echo $1" >scripts/pre-push.sh; }
workflow() { printf 'jobs:\n  live:\n    steps:\n      - name: Tests\n        run: %s\n' "$1" >.github/workflows/ci.yml; }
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
hook other
suites "a lib a a t,!cost" "a test live a::live @real"
job "$run"
ignored "a test no job runs" 'the ignored test "a cost"'
echo '{"a cost": "It needs a machine that nobody else uses."}' >scripts/manual-tests.json
ignored "every test accounted for" ""
job "$run --release"
ignored "a command with options that select nothing" ""
workflow 'scripts/check.sh --only other'
ignored "a check nothing runs" 'neither a CI job nor the pre-push hook runs the ignored test "a::live real"'
hook live
ignored "a check only the pre-push hook runs" ""
hook other
workflow '"true" # scripts/check.sh --only live'
ignored "a check a comment names" 'neither a CI job nor the pre-push hook runs the ignored test "a::live real"'
workflow "$run"
ignored "a command in the workflow" "ci.yml:5  T2: this runs ignored tests in a way scripts/ignored-tests.sh cannot read (run: $run)
neither a CI job nor the pre-push hook runs the ignored test \"a::live real\""
job "$run"
echo '{"a cost": "slow"}' >scripts/manual-tests.json
ignored "an entry without a reason" '"a cost" has no reason'
echo '{"a cost": "It needs a machine that nobody else uses.", "a gone": "It needs a machine that nobody else uses."}' >scripts/manual-tests.json
ignored "a stale entry" 'no ignored test is called "a gone"'
echo '{"a cost": "It needs a machine that nobody else uses.", "a::live real": "It needs a machine that nobody else uses."}' >scripts/manual-tests.json
ignored "an entry a job runs" 'a CI job or the pre-push hook runs "a::live real"'
echo '{"a cost": "It needs a machine that nobody else uses."}' >scripts/manual-tests.json
job "$run --lib"
ignored "a command that leaves the test's binary out" 'crates/a/tests/live.rs:1  T2: neither a CI job nor the pre-push hook runs the ignored test "a::live real"'
job "$run --test live"
ignored "a command that names the test's binary" ""
job "$run --lib --test live"
ignored "a command that names it beside another" ""
job "$run --test other"
ignored "a command that names another binary" 'crates/a/tests/live.rs:1  T2: neither a CI job nor the pre-push hook runs the ignored test "a::live real"'
job "$run -E 'test(real)'"
ignored "a filter on the command line" "check.sh:1  T2: this runs ignored tests in a way scripts/ignored-tests.sh cannot read (-E 'test(real)')
neither a CI job nor the pre-push hook runs the ignored test \"a::live real\""
job "cargo test -- --ignored"
ignored "cargo test" "check.sh:1  T2: this runs ignored tests in a way scripts/ignored-tests.sh cannot read (check_live() { cargo test -- --ignored; })
neither a CI job nor the pre-push hook runs the ignored test \"a::live real\""

# --- lib/affected.sh

# affects <groups, separated by spaces> <file to change>
affects() {
    tests=$((tests + 1))
    fresh
    mkdir -p "$(dirname "$2")"
    echo '// changed' >>"$2"
    git add -A
    [ "$(scripts/lib/affected.sh | xargs)" = "$1" ] || flunk "$2 affects: $(scripts/lib/affected.sh | xargs)"
}
affects "rust python live" crates/evy-host/src/a.rs
affects "rust" crates/evy-desktop/src/a.rs
affects "rust live" crates/a/src/lib.rs
affects "rust python live classifier" Cargo.lock
affects "rust python live classifier" crates/evy-host/src/engine/classifier/a.rs
affects "rust python live classifier" config/contracts/permission-a.json
affects "rust python" training/permissions/a.py
affects "rust" scripts/a.sh
affects "rust live" scripts/latest-runtimes.sh
affects "rust python live" .github/workflows/ci.yml
affects "" docs/rules.md
affects "" crates.md

fresh
tests=$((tests + 4))
[ "$(scripts/lib/affected.sh --all | xargs)" = "rust python live classifier" ] || flunk "--all: $(scripts/lib/affected.sh --all)"
echo '// changed' >>crates/a/src/lib.rs
[ "$(scripts/lib/affected.sh | xargs)" = "rust live" ] || flunk "a change that is not staged is not seen"
if scripts/lib/affected.sh --paths other >"$TMP/out" 2>&1; then flunk "an unknown group has paths"; fi
# `git diff` fails, and nothing else does.
REAL_GIT=$(command -v git)
export REAL_GIT
cat >"$TMP/bin/git" <<'END'
#!/usr/bin/env bash
[ "$1" != diff ] || exit 128
exec "$REAL_GIT" "$@"
END
chmod +x "$TMP/bin/git"
hash -r
if scripts/lib/affected.sh >"$TMP/out" 2>&1; then flunk "a failing diff passed: $(cat "$TMP/out")"; fi
rm "$TMP/bin/git"
hash -r

# --- pre-push.sh

# The stand-in for check.sh writes its arguments down, then does what $STUB/check says. It reads its
# stdin, as a real check may.
cat >"$TMP/check.sh" <<'END'
#!/usr/bin/env bash
cat >/dev/null
echo "${EVY_LIVE_PROFILE:+$EVY_LIVE_PROFILE }$*" >>"$STUB/ran"
# until_there <pattern>: waits for a file.
until_there() {
    for _ in $(seq 300); do
        if compgen -G "$1" >/dev/null; then return; fi
        sleep 0.1
    done
    echo "no $1 after 30 seconds"
    exit 1
}
. "$STUB/check"
END
chmod +x "$TMP/check.sh"

# to_push <file to change>: on a repository whose checks pass.
to_push() {
    fresh
    cp "$TMP/check.sh" scripts/check.sh
    commit "stand-in"
    git update-ref refs/remotes/origin/main HEAD
    echo : >"$STUB/check"
    mkdir -p "$(dirname "$1")"
    echo '// changed' >>"$1"
    git add -A
}
# pushed <what> <exit status> <the runs of check.sh, one a line> [<option of pre-push.sh>]. Clippy runs
# beside the tests, so either may start first.
pushed() {
    local status=0
    tests=$((tests + 1))
    : >"$STUB/ran"
    scripts/pre-push.sh ${4:+"$4"} >"$TMP/out" 2>&1 || status=$?
    [ "$status" = "$2" ] || flunk "$1: exit status $status: $(cat "$TMP/out")"
    [ "$(clippy_first)" = "$3" ] || flunk "$1: ran [$(cat "$STUB/ran")] $(cat "$TMP/out")"
}
clippy_first() { awk '$2 == "clippy"' "$STUB/ran" && awk '$2 != "clippy"' "$STUB/ran"; }
# says <what> <text>: the last run printed it.
says() { grep -qF -- "$2" "$TMP/out" || flunk "$1 is not reported: $(cat "$TMP/out")"; }
rust="--only clippy
--only tests-host tests-desktop doctests screenshots ignored-tests coverage diff-cover stress"
live="--only live-scripted-1
live-scripted-1 --only live-stress
--only live-scripted-2
live-scripted-2 --only live-stress
--only live-scripted-3
live-scripted-3 --only live-stress"

to_push docs/rules.md
pushed "a change nothing slow covers" 0 ""
says "a check left out" 'pre-push: clippy: not run, as the branch changes nothing it covers'

to_push crates/evy-desktop/src/a.rs
tests=$((tests + 1))
scripts/pre-push.sh --print >"$TMP/out"
[ "$(grep -c ': to run$' "$TMP/out")" = 2 ] || flunk "--print: $(cat "$TMP/out")"
[ ! -s "$STUB/ran" ] || flunk "--print ran $(cat "$STUB/ran")"
pushed "a change to the desktop" 0 "$rust"
pushed "the same files again" 0 ""
says "a stamp" 'pre-push: clippy: already passed on these files'
commit "the same files"
pushed "the same files, committed" 0 ""
echo 'docs' >>docs/rules.md
pushed "a change they do not cover" 0 ""
echo '// more' >>crates/evy-desktop/src/a.rs
pushed "a change that is not staged" 0 "$rust"
commit "the same files"
pushed "the same change, committed" 0 ""
# The files are the same, and the branch now changes less of them.
git update-ref refs/remotes/origin/main HEAD~1
pushed "another base" 0 "$rust"
echo '// more' >>crates/a/src/lib.rs
pushed "a change to the host" 0 "$rust"
says "the live tests left out" 'pre-push: live-scripted-1: not run without --live'
tests=$((tests + 1))
scripts/pre-push.sh --live --print >"$TMP/out"
[ "$(grep -c ': to run$' "$TMP/out")" = 6 ] || flunk "--live --print: $(cat "$TMP/out")"
pushed "the live tests, asked for" 0 "$live" --live
pushed "an option it does not have" 1 "" --all

to_push config/classifier/a.json
pushed "a change to the classifier" 0 "$rust
--only classifier-cost"

# Clippy fails once the tests run, and the tests wait for Clippy: they do run beside each other. The
# tests would then go on for a minute.
to_push crates/evy-desktop/src/a.rs
cat >"$STUB/check" <<'END'
if [ "$2" = clippy ]; then
    touch "$STUB/clippy-began"
    until_there "$STUB/tests-pid"
    echo "a lint"
    exit 1
fi
until_there "$STUB/clippy-began"
sleep 60 &
echo "$!" >"$STUB/tests-pid.new"
mv "$STUB/tests-pid.new" "$STUB/tests-pid"
wait
END
pushed "Clippy failing beside the tests" 1 "$rust"
says "what Clippy found" "a lint"
says "that Clippy failed" "pre-push: clippy failed"
for _ in $(seq 50); do
    kill -0 "$(cat "$STUB/tests-pid")" 2>/dev/null || break
    sleep 0.1
done
if kill -0 "$(cat "$STUB/tests-pid")" 2>/dev/null; then flunk "the tests go on after Clippy failed"; fi

to_push crates/evy-desktop/src/a.rs
cat >"$STUB/check" <<'END'
if [ "$2" = tests-host ]; then
    until_there 'target/check/passed/clippy-*'
    exit 1
fi
END
pushed "a check that fails" 1 "$rust"
echo : >"$STUB/check"
pushed "what is left after a failure" 0 "$(tail -n 1 <<<"$rust")"

to_push crates/evy-desktop/src/a.rs
cat >"$STUB/check" <<'END'
if [ "$2" = tests-host ]; then
    until_there 'target/check/passed/clippy-*'
    echo '// edited' >>crates/evy-desktop/src/a.rs
fi
END
pushed "an edit during the last check" 0 "$rust"
says "the edit" 'its files changed while it ran'
git checkout -q -- crates/evy-desktop/src/a.rs
echo : >"$STUB/check"
pushed "the check that has no stamp" 0 "$(tail -n 1 <<<"$rust")"

finish
