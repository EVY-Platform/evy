#!/usr/bin/env bash
# Test scripts/rules.sh, scripts/rules-change.sh and the scripts in scripts/lib on throwaway
# repositories: each rule must fire on its failing examples and nowhere else. No build, no network.
#
#   scripts/rules-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/test-harness.sh
. "$ROOT/scripts/lib/test-harness.sh"

# A clean repository with one check, one fixture and its reader, on the branch `main`.
template() {
    mkdir -p "$REPO"/{scripts/lib,src,docs/upstream,config/fixtures,.github/workflows}
    cd "$REPO"
    git init -q -b main
    cp "$ROOT"/scripts/{rules,rules-change}.sh scripts/
    cp "$ROOT"/scripts/lib/{*.awk,diff-lines.sh,git-hooks.sh,base-branch.sh,common.sh,fixture-readers.sh} scripts/lib/
    one_sided ""
    cp "$ROOT/docs/rules.md" docs/
    checks lint
    pushes
    cat >.github/workflows/ci.yml <<'END'
jobs:
  lint:
    steps:
      - uses: actions/checkout@v7
      - name: Install
        run: pipx install tool
      - name: Lint
        run: scripts/check.sh --only lint
END
    echo '{"a": 1}' >config/fixtures/read.json
    echo 'const READ: &str = include_str!("../config/fixtures/read.json");' >src/reader.rs
    echo '# A limitation' >docs/upstream/limit.md
    save_template
}

# one_sided <entry, or empty>: rules.sh with only this in ONE_SIDED.
one_sided() {
    awk -v entry="$1" '
        /^ONE_SIDED=/ { print "ONE_SIDED=\"" entry "\""; inside = 1 }
        !inside
        /"$/ { inside = 0 }' "$ROOT/scripts/rules.sh" >scripts/rules.sh
}

# checks <name...>: a check.sh with these checks.
checks() {
    printf '#!/usr/bin/env bash\n[ "$*" = --list ] || exit 9\n' >scripts/check.sh
    printf 'echo %s\n' "$@" >>scripts/check.sh
}

# pushes [<name...>]: a pre-push.sh with these checks.
pushes() {
    printf '#!/usr/bin/env bash\n[ "$*" = --list ] || exit 9\n' >scripts/pre-push.sh
    [ $# = 0 ] || printf 'echo %s\n' "$@" >>scripts/pre-push.sh
}

template

# expect <what> <"file:line id" lines, or empty> <rules.sh arguments...>
expect() {
    local what=$1 want=$2
    shift 2
    expect_violations "$what ($1)" "$want" scripts/rules.sh "$@"
}

# The examples share one repository, and one run in each mode checks them all. The name of its file
# tells which example failed.
fresh_repo
: >"$TMP/examples"

# example <file> <"line id, ..." or empty>: adds the text on stdin as an example.
example() {
    mkdir -p "$(dirname "$1")"
    cat >"$1"
    while IFS= read -r part; do
        [ -z "$part" ] || echo "$1:$part" >>"$TMP/examples"
    done < <(tr ',' '\n' <<<"$2" | sed 's/^ *//')
}

lines() {
    local i
    for ((i = 0; i < $1; i++)); do echo "$2"; done
}

# C1
example src/C1-markers.rs "1 C1, 2 C1, 3 C1, 6 C1" <<'END'
// TODO: finish
let a = 1; // FIXME
/// HACK around it
// TODO(https://example.invalid/1): finish
let b = "TODO";
/* XXX */
// mktemp takes XXXXXX, and TODOS is a word
END
example src/C1-in-a-script.sh "2 C1" <<'END'
echo "# TODO: a string"
echo a # TODO: finish
echo "${a#TODO}"
cat <<END_TEXT
# TODO: text
END_TEXT
END
example src/C1-in-Python.py "1 C1, 3 C1" <<'END'
"""TODO: finish"""
a = "# TODO"
b = 1  # TODO
END

# C2
example src/C2-history.rs "1 C2, 2 C2, 3 C2, 4 C2" <<'END'
// Previously a list
// The queue no longer blocks
// It used to block
let a = 1; // now we wait
// The key is used to sign, and may be only used by one host
let b = "no longer";
END

# C3
{ lines 15 '//! Header'; echo 'fn a() {}'; } | example src/C3-at-the-limit.rs ""
{ lines 16 '//! Header'; echo 'fn a() {}'; } | example src/C3-over-the-limit.rs "1 C3"
long=$(printf '//! %096d' 0)
{ lines 14 '//! Header'; echo "$long"; echo 'fn a() {}'; } | example src/C3-a-full-line.rs ""
{ lines 14 '//! Header'; echo "${long}0"; echo 'fn a() {}'; } | example src/C3-joined-lines.rs "1 C3"
{ echo 'mod a {'; lines 16 '    //! Header'; echo '}'; } | example src/C3-in-an-inner-module.rs "2 C3"

# C4
example src/C4-in-Rust.rs "1 C4, 2 C4, 3 C4, 4 C4, 5 C4, 6 C4" <<'END'
// let a = b;
// self.run(a)?;
// if a == b {
// }
// use std::path::Path;
// #[test]
// Use the lock; it is released when the call returns;
// if the host is gone, the call fails;
// let the caller decide;
/// let a = b;
// Example (see `run`):
// return early when it fails;
END
example src/C4-in-a-script.sh "1 C4, 2 C4, 3 C4" <<'END'
# echo "a"
# A=$(run b)
# if [ -f a ]; then
# if it exists, then
# echo prints it
END
example src/C4-in-TypeScript.ts "1 C4, 2 C4" <<'END'
// const a = run(b);
// import { a } from "b";
// constant for each run;
END
example src/C4-in-TOML.toml "1 C4" <<'END'
# serde = "1"
# Each entry: { id = "a" }.
END

# W2
example src/W2-in-a-script.sh "2 W2, 8 W2" <<'END'
#!/usr/bin/env bash
# shellcheck disable=SC2015
a && b || c
# Either failing is an error.
# shellcheck disable=SC2015
a && b || c

# shellcheck disable=SC2016
echo '$a'
END
example src/W2-in-Python.py "1 W2, 3 W2" <<'END'
import a  # noqa: F401
import b  # noqa: F401  (registers itself)
c = 1  # type: ignore[assignment]
d = 1  # type: ignore[assignment]  # the stub is wrong
END
example src/W2-in-TypeScript.ts "1 W2, 3 W2" <<'END'
// biome-ignore lint/style/useConst:
let a = 1;
// eslint-disable-next-line no-console
let b = 1;
// biome-ignore lint/style/useConst: assigned by the loader
let c = 1;
// eslint-disable-next-line no-console -- the hook has no logger
END

# W4
example src/W4.rs "4 W4, 6 W4, 8 W4, 10 W4" <<'END'
// WORKAROUND(docs/upstream/limit.md): the server hides it.
// This workaround ends with its call.
fn a() {}
// WORKAROUND(docs/upstream/gone.md): the server hides it.
fn b() {}
// WORKAROUND: the server hides it.
fn c() {}
// WORKAROUND(README.md): the server hides it.
fn d() {}
// Works around the server.
END

# F2
example src/F2.rs "1 F2, 2 F2, 3 F2, 4 F2, 5 F2, 10 F2, 11 F2, 12 F2, 13 F2" <<'END'
let fallback = 1;
// Runs degraded
// A best-effort write
let a = "off for now";
// Carry on without it
for now in times {}
// For nowhere
let a = Clock::FallBack(fall_back);
router.fallback(handler);
const FALLBACK_MODEL: A = a;
// Falls back to typing
let a = "fall back to typing";
/// Falling back, it types
let falls_back = fall_back_to(FallBack);
// If the owner lets the queue fall back, it waits
END
example docs/a.md "1 F2" <<<'There is a fallback.'
{ cat "$ROOT/docs/rules.md" && echo '"fallback" and "for now"'; } | example docs/rules.md ""
example AGENTS.md "" <<<'no fallback'

# T7
{ printf '#[cfg(test)]\nmod tests {\n'; lines 298 '    use a::b;'; echo '}'; } |
    example src/T7-at-the-limit.rs ""
{ printf '#[cfg(test)]\nmod tests {\n'; lines 299 '    use a::b;'; echo '}'; } |
    example src/T7-over-the-limit.rs "2 T7"
{ printf '#[cfg(test)]\nmod tests;\nmod a {\n'; lines 400 '    use a::b;'; echo '}'; } |
    example src/T7-on-code.rs ""

# L5
example src/L5.rs "1 L5, 3 L5, 5 L5" <<'END'
use super::super::a;
use super::b;
    super::super::c();
/// [`super::super::a`]
let d = Vec::<super::super::D>::new();
let e = "super::super::e";
pub(in super::super) fn f() {}
END
example src/L5-grouped.rs "1 L5, 2 L5, 3 L5, 5 L5, 10 L5" <<'END'
use super::{super::x};
use super::{a, b::{c, d}, super::{x, y}};
use {crate::a, super::super::b};
use super::super::{
    a,
    b,
};
use super::{
    a,
    super::{b, c},
};
use super::{self, a::b, c};
use crate::{super_a, a::b};
END
example src/L5-renamed.rs "1 L5, 2 L5, 3 L5, 6 L5" <<'END'
use super::super as up;
use super::{super as above, a};
use self::super::super::a as b;
use super::{
    a as c,
    super::d as e,
};
use super::a as up_one;
END

# F1
example src/F1.rs "1 F1, 2 F1, 3 F1, 4 F1, 5 F1, 6 F1, 7 F1, 8 F1" <<'END'
let (Ok(()) | Err(_)) = a.send(b);
let (Err(_) | Ok(_)) = a.send(b);
    Ok(()) | Err(_) => {}
    Ok(_) | Err(_) => {}
let (Ok(..) | Err(..)) = a.send(b);
let (Err(..) | Ok(())) = a.send(b);
    Ok(..) | Err(_) => {}
    Err(_) | Ok(..) => (),
let (Ok(a), Err(b)) = pair;
    Ok(()) | Err(Closed) => {}
    Ok(()) | Err(_) => stop(),
// let (Ok(()) | Err(_)) in prose
END

# T4
example config/fixtures/unread.json "1 T4" <<<'{"b": 2}'

examples=$(LC_ALL=C sort -t : -k 1,1 -k 2,2n "$TMP/examples")
git add -A -N
files=()
while IFS= read -r file; do files+=("$REPO/$file"); done < <(git diff --name-only)
git reset -q
expect "the examples" "$examples" --files "${files[@]}"
git add -A
expect "the examples" "$examples" --staged
# W3 has its own tests: put the examples with suppressions in the base.
git reset -q
git add src/W2*
git -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -qm suppressions
git update-ref refs/remotes/origin/main HEAD
git add -A
expect "the examples" "$examples" --all

# T4: reads <file type> <kind or empty>: whether the text on stdin loads config/fixtures/a/N.json.
# Each example gets a number for its N and a file of its own, and one run checks them all.
fresh_repo
mkdir -p config/fixtures/a
number=0 unread="" index=""
reads() {
    number=$((number + 1))
    echo "$number" >"config/fixtures/a/$number.json"
    sed "s/N\.json/$number.json/" >"src/T4-$number.$1"
    if [ -n "$2" ]; then
        index+="config/fixtures/a/$number.json src/T4-$number.$1 $2"$'\n'
    else
        unread+="config/fixtures/a/$number.json:1 T4"$'\n'
    fi
}
reads rs "" <<<'// config/fixtures/a/N.json'
reads rs "" <<<'const A: &str = "../config/fixtures/a/N.json";'
reads rs "" <<'END'
fn a() {
    let unused = root.join("config/fixtures/a/N.json");
    // unused
    panic!("unused: config/fixtures/a/N.json is broken");
}
END
reads rs "" <<<'fn a() { b.expect("config/fixtures/a/N.json"); }'
reads rs include <<<'const A: &str = include_str!("../config/fixtures/a/N.json");'
reads rs include <<'END'
static A: LazyLock<B> = LazyLock::new(|| {
    serde_json::from_slice(include_bytes!(
        "../../config/fixtures/a/N.json" // the calls
    ))
});
END
reads rs read <<'END'
let a = std::fs::read_to_string(
    root
        .join("config/fixtures")
        .join("a/N.json"),
)?;
END
reads rs name <<'END'
const A: &str =
    "config/fixtures/a/N.json";
fn a() { load(A) }
END
reads rs name <<<'pub(crate) const A: &str = "config/fixtures/a/N.json";'
reads rs path <<<'fn a() { load("config/fixtures/a/N.json"); }'
reads py name <<'END'
A = REPO / "config" / "fixtures" / "a" / "N.json"
def a(): return A.read_text()
END
reads py "" <<'END'
"""Reads config/fixtures/a/N.json"""
A = REPO / "config/fixtures/a/N.json"
END
reads py read <<<'with open(os.path.join("config", "fixtures", "a", "N.json")) as file: pass'
reads ts read <<<'const a = JSON.parse(readFileSync("config/fixtures/a/N.json", "utf8"));'
reads ts read <<<'import a from "../config/fixtures/a/N.json";'
reads sh path <<'END'
cat "$ROOT/config/fixtures/a/N.json"
END
reads sh "" <<<'echo "see config/fixtures/a/N.json"'
git add -A
expect "T4 what loads a fixture" "$(LC_ALL=C sort -t : -k 1,1 <<<"${unread%$'\n'}")" --staged
expect "T4 what loads a fixture" "$(LC_ALL=C sort -t : -k 1,1 <<<"${unread%$'\n'}")" --all
diff <(sort <<<"${index%$'\n'}") <(scripts/lib/fixture-readers.sh | tr '\034' ' ' | sed -nE 's|^(config/fixtures/a/.*) [0-9]+ |\1 |p' | sort) >&2 ||
    flunk "the fixture index has other readers or kinds"
fresh_repo
cat >z.sh <<'END'
HOOK_FIXTURES="$ROOT/config/fixtures" python a.py
END
echo 'WIRE = json.loads((Path(os.environ["HOOK_FIXTURES"]) / "wire.json").read_text())' >a.py
echo '{"b": 2}' >config/fixtures/wire.json
git add -A
expect "T4 read from a folder a script names" "" --all
rm z.sh
expect "T4 a folder no script names" "config/fixtures/wire.json:1 T4" --all

fresh_repo
printf 'fn a() {}\nconst A: &str = include_str!(\n    "../config/fixtures/read.json"\n);\n' >src/a.rs
tests=$((tests + 1))
diff <(printf 'config/fixtures/read.json|src/%s|include\n' 'a.rs|3' 'reader.rs|1') \
    <(scripts/lib/fixture-readers.sh --untracked | sort | tr '\034' '|') >&2 || flunk "the fixture index is wrong"
echo 'const B: &str = include_str!("../config/fixtures/unread.json");' >src/a.rs
echo '{"b": 2}' >config/fixtures/unread.json
git add -A
expect "T4 read" "" --staged
echo '{"b": 2}' >config/copied.json
git add -A
expect "T4 copy" "config/fixtures/unread.json:1 T4" --staged
fresh_repo
git rm -q src/reader.rs
expect "T4 reader deleted" "config/fixtures/read.json:1 T4" --staged

# B2
# steps: a workflow with the steps on stdin, after line 3.
steps() { { printf 'jobs:\n  a:\n    steps:\n' && cat; } >.github/workflows/ci.yml; }
CI=.github/workflows/ci.yml
fresh_repo
sed 's/run: scripts.*/run: true/' "$CI" >"$TMP/ci.yml"
cp "$TMP/ci.yml" "$CI"
expect "B2 a check replaced by true" "scripts/check.sh:1 B2" --all
grep -q 'no CI step runs the check "lint"' "$TMP/out" || flunk "B2 does not name the check"
expect "B2 the workflow edited" "scripts/check.sh:1 B2" --files "$CI"
git add -A
expect "B2 the workflow staged" "scripts/check.sh:1 B2" --staged
fresh_repo
checks lint tests
expect "B2 a new check" "scripts/check.sh:1 B2" --files scripts/check.sh
git add -A
expect "B2 a new check" "scripts/check.sh:1 B2" --staged
echo '// other' >src/a.rs
expect "B2 is not read for another file" "" --files src/a.rs
steps <<'END'
      - run: scripts/check.sh --only lint
      - name: Tests
        run: scripts/check.sh --only test
END
expect "B2 a name check.sh does not have" "$CI:6 B2
scripts/check.sh:1 B2" --all

# Every way to write it that counts, over several steps, jobs and files.
fresh_repo
checks a b c d e f g h i
steps <<'END'
      - run: scripts/check.sh --only a
      - name: Two
        env:
          EVY_BASE: origin/main
        run: "scripts/check.sh --only b c --changed" # both
      - name: Lines
        run: |
          # scripts/check.sh --only unknown
          options=()
          scripts/check.sh --only d "${options[@]}" | tee -a "$GITHUB_STEP_SUMMARY"
          scripts/check.sh --only e \
            --only f
      - name: Folded
        run: >-
          scripts/check.sh
          --only g
  b:
    steps:
    - name: At the indent of its key
      run: scripts/check.sh --changed --only h
    env:
      run: scripts/check.sh --only unknown
END
printf 'jobs:\n  a:\n    steps:\n      - run: scripts/check.sh --only i\n' >.github/workflows/other.yaml
git add -A
expect "B2 the ways to run a check" "" --all
expect "B2 the ways to run a check" "" --staged

# What only looks like it.
steps <<'END'
      - run: scripts/check.sh --only a || true
      - run: scripts/check.sh --only a --changed || true
      - run: if false; then scripts/check.sh --only a; fi
      - run: echo scripts/check.sh --only a
      - run: scripts/check.sh
      - run: EVY_BASE=a scripts/check.sh --only a
      - run: scripts/check.sh --only ${{ matrix.check }}
      - name: scripts/check.sh --only a
        # run: scripts/check.sh --only a
        with:
          run: scripts/check.sh --only a
          script: |
            run: scripts/check.sh --only a
END
checks a i
expect "B2 what does not run the check" "$(printf "$CI:%s B2\n" 4 5 6 7 8 9 10)
scripts/check.sh:1 B2" --all

fresh_repo
for list in 'exit 1' 'exit 0' 'echo "Not a name"; echo lint'; do
    echo "$list" >scripts/check.sh
    expect "B2 check.sh --list with $list" "$([ "$list" != 'exit 0' ] || echo "$CI:8 B2" && echo "scripts/check.sh:1 B2")" \
        --files scripts/check.sh
done

fresh_repo
checks lint local
one_sided "local|check.sh|it needs a display"
expect "B2 a check only check.sh runs" "" --all
one_sided "local|check.sh|"
expect "B2 an exception without a reason" "scripts/rules.sh:1 B2" --all
one_sided "local|CI|it needs the runner"
expect "B2 an exception for the wrong side" "scripts/check.sh:1 B2
scripts/rules.sh:1 B2" --all
checks lint
one_sided "local|check.sh|it needs a display"
expect "B2 an exception that is gone" "scripts/rules.sh:1 B2" --all
sed 's/--only lint/--only lint runner/' "$CI" >"$TMP/ci.yml"
cp "$TMP/ci.yml" "$CI"
one_sided "runner|CI|it needs the runner"
expect "B2 a check only CI runs" "" --all

# The pre-push hook is a third place.
fresh_repo
pushes lint
expect "B2 a check all three run" "" --all
pushes slow
expect "B2 a check only the hook runs" "scripts/pre-push.sh:1 B2" --files scripts/pre-push.sh
one_sided "slow|pre-push|it takes twenty minutes"
expect "B2 a check only the hook runs, with a reason" "" --all
pushes
expect "B2 a check the hook lost" "scripts/rules.sh:1 B2" --all
grep -q '"slow" runs in pre-push, but it runs in nowhere' "$TMP/out" || flunk "B2 does not say where the check runs"
checks lint slow
one_sided "slow|check.sh+pre-push|it takes twenty minutes"
expect "B2 a check the hook lost and check.sh has" "scripts/rules.sh:1 B2" --all
pushes slow
expect "B2 a check check.sh and the hook run" "" --all
one_sided "slow|check.sh|it takes twenty minutes"
expect "B2 an exception that leaves the hook out" "scripts/rules.sh:1 B2" --all
one_sided "slow|check.sh+CI|it takes twenty minutes"
expect "B2 an exception that is none" "scripts/check.sh:1 B2
scripts/rules.sh:1 B2
scripts/rules.sh:1 B2" --all
echo 'exit 1' >scripts/pre-push.sh
expect "B2 pre-push.sh --list fails" "scripts/pre-push.sh:1 B2" --all

# W3 and S2, which compare with the base and only with --all.
base_here() {
    commit "$1"
    git update-ref refs/remotes/origin/main HEAD
}
allow() { printf '#[allow(dead_code, reason = "a")]\nfn %s() {}\n' "$1"; }
fresh_repo
{ allow a && allow b; } >src/a.rs
allow c >src/b.rs
base_here "three suppressions"
expect "W3 at the base's count" "" --all
{ allow a && allow b && allow c; } >src/a.rs
expect "W3 above" "src/a.rs:5 W3" --all
grep -q 'W3: 1 more suppression than the base (#\[allow\] +1)' "$TMP/out" || flunk "W3 does not name the kind"
git add -A
expect "W3 is not measured" "" --staged
echo 'fn c() {}' >src/b.rs
expect "W3 moved to another file" "" --all
echo 'import a  # noqa: F401  (registers itself)' >src/a.py
git add -A
expect "W3 another kind" "src/a.py:1 W3" --all
rm src/a.py
allow a >src/a.rs
expect "W3 below" "" --all
{ allow a && printf '#[expect(\n    dead_code,\n    reason = "a"\n)]\nfn b() {}\n'; } >src/a.rs
printf '// #[expect(dead_code)] in prose\nlet a = "#[allow(x)]";\n' >src/b.rs
expect "W3 one kind for another" "" --all
git mv src/a.rs src/moved.rs
expect "W3 moved file" "" --all

# rustfmt splits a long attribute over several lines.
fresh_repo
split=$'#[cfg_attr(\n    not(feature = "a"),\n    LINT(\n        dead_code,\n        reason = "a"\n    )\n)]\nfn a() {}'
echo "${split/LINT/expect}" >src/a.rs
echo "#!${split#\#}" | sed 's/LINT/allow/' >src/b.rs
echo '#[cfg_attr(test, allow(dead_code, reason = "a"), expect(unused, reason = "a"))]' >src/c.rs
printf '#[cfg_attr(\n    test,\n    derive(Debug)\n)]\nfn a() { b.expect("c"); allow(d); }\n' >src/d.rs
git add -A
expect "W3 split over lines" "src/a.rs:3 W3" --all
grep -q 'W3: 4 more .*(#\[allow\] +2, #\[expect\] +2)' "$TMP/out" ||
    flunk "W3 miscounts a split cfg_attr: $(cat "$TMP/out")"
printf '#[expect(\n    dead_code,\n    reason = "a"\n)]\nfn a() {}\n#[allow(\n    unused,\n    reason = "a"\n)]\nfn b() {}\n' >src/a.rs
rm src/b.rs src/c.rs
expect "W3 split over lines" "src/a.rs:6 W3" --all
grep -q 'W3: 2 more ' "$TMP/out" || flunk "W3 miscounts a split attribute: $(cat "$TMP/out")"


# The kinds are listed in one order, whichever awk counts them.
fresh_repo
allow a >src/a.rs
echo '#[expect(dead_code, reason = "a")]' >>src/a.rs
printf 'import a  # noqa: F401  (registers itself)\nb = 1  # type: ignore[assignment]  # the stub is wrong\n' >src/a.py
printf '# Either failing is an error.\n# shellcheck disable=SC2015\na && b || c\n' >src/a.sh
printf '// biome-ignore lint/style/useConst: assigned by the loader\nlet a = 1;\n' >src/a.ts
git add -A
expect "W3 every kind" "src/a.py:2 W3" --all
grep -qF '(#[allow] +1, #[expect] +1, biome-ignore +1, noqa +1, shellcheck +1, type: ignore +1)' "$TMP/out" ||
    flunk "W3 does not sort the kinds: $(cat "$TMP/out")"

fresh_repo
mkdir -p crates/a/tests crates/a/src/bin
head='#![expect(clippy::unwrap_used, reason = "test code")]'
long=$'#![expect(\n    clippy::unwrap_used,\n    reason = "test code"\n)]'
echo "$head" >crates/a/tests/a.rs
echo "$long" >crates/a/src/bin/a.rs
git add -A
expect "W3 heading of a test file" "" --all
echo "$head" >crates/a/src/lib.rs
git add -A
expect "W3 the same in the library" "crates/a/src/lib.rs:1 W3" --all
rm crates/a/src/lib.rs
printf '#![expect(\n    clippy::unwrap_used,\n    dead_code,\n    reason = "a"\n)]\n' >crates/a/tests/a.rs
expect "W3 a heading with another lint" "crates/a/tests/a.rs:3 W3" --all
echo '#[expect(clippy::unwrap_used, reason = "a")]' >crates/a/tests/a.rs
expect "W3 one item of a test file" "crates/a/tests/a.rs:1 W3" --all

fresh_repo
lines 1000 'use a::b;' >src/a.rs
git add -A
expect "S2 at the limit" "" --all
lines 1001 'use a::b;' >src/a.rs
expect "S2 new and over the limit" "src/a.rs:1001 S2" --all
base_here "a large file"
expect "S2 as long as at the base" "" --all
lines 1002 'use a::b;' >src/a.rs
expect "S2 longer than at the base" "src/a.rs:1002 S2" --all
lines 1001 'use a::b;' >src/a.rs
git mv src/a.rs src/b.rs
expect "S2 moved" "" --all
lines 999 'use a::b;' >src/b.rs
expect "S2 shorter" "" --all
lines 2000 'text' >docs/a.md
git add -A
expect "S2 on text" "" --all

# --allow-increase lets W3 and S2 pass with a notice, and nothing else.
allowed() {
    tests=$((tests + 1))
    local status=0
    scripts/rules.sh --all --allow-increase >"$TMP/out" 2>&1 || status=$?
    [ "$status" = "$1" ] || flunk "--allow-increase: exit status $status, expected $1"
    grep -qx "src/a.rs:1002  S2: file is 1002 lines (it was 1001). Allowed by the \`rules-change\` label." "$TMP/out" ||
        flunk "--allow-increase does not report S2"
    grep -qx "src/b.rs:1  W3: 1 more suppression than the base (#\[allow\] +1). Allowed by the \`rules-change\` label." "$TMP/out" ||
        flunk "--allow-increase does not report W3"
}
fresh_repo
lines 1001 'use a::b;' >src/a.rs
base_here "a large file"
lines 1002 'use a::b;' >src/a.rs
allow b >src/b.rs
git add -A
expect "increases" "src/a.rs:1002 S2
src/b.rs:1 W3" --all
grep -q "S2: .* takes the owner's .rules-change. label" "$TMP/out" || flunk "S2 does not name the label"
allowed 0
echo '// TODO: finish' >src/c.rs
git add -A
allowed 1
grep -q '^src/c.rs:1  C1: ' "$TMP/out" || flunk "--allow-increase hides another rule"
if scripts/rules.sh --staged --allow-increase >/dev/null 2>&1; then flunk "--staged took --allow-increase"; fi

# A base without the script is a base like any other.
fresh_repo
mv scripts/rules.sh "$TMP/rules.sh"
base_here "before the rules"
mv "$TMP/rules.sh" scripts/rules.sh
lines 1001 'use a::b;' >src/a.rs
git add -A
expect "W3 and S2 before the rules" "scripts/rules.sh:$(sed -n '/shellcheck disable/=' scripts/rules.sh) W3
src/a.rs:1001 S2" --all

# Changed lines: only what is new is read, staged content is what counts, and the base is the
# merge base.
fresh_repo
printf '// It used to wait\nfn a() {}\n' >src/a.rs
commit old
git update-ref refs/remotes/origin/main HEAD
echo '// It no longer waits' >>src/a.rs
expect "changed lines" "src/a.rs:3 C2" --files src/a.rs
expect "changed lines" "src/a.rs:3 C2" --all
expect "nothing staged" "" --staged
git add -A
echo 'fn a() {}' >src/a.rs
expect "staged content" "src/a.rs:3 C2" --staged
expect "working tree" "" --files src/a.rs
git checkout -q -- src/a.rs
commit new
expect "committed" "" --files src/a.rs
expect "committed" "src/a.rs:3 C2" --all
export EVY_BASE=HEAD
expect "committed, with a base by name" "" --all
unset EVY_BASE

# Files outside the repository and ignored ones are not checked; a missing one is an error.
echo '// TODO: finish' >"$TMP/outside.rs"
echo 'ignored.rs' >.gitignore
cp "$TMP/outside.rs" ignored.rs
expect "outside" "" --files "$TMP/outside.rs" ignored.rs
if scripts/rules.sh --files src/missing.rs 2>/dev/null; then flunk "a missing file passed"; fi
if EVY_BASE=no-such-ref scripts/rules.sh --all 2>/dev/null; then flunk "a missing base passed"; fi
if scripts/rules.sh --all --base HEAD 2>/dev/null; then flunk "--all took --base"; fi

# The base branch: main, with `one` on it, `two` on that, and `three` on that.
based() {
    tests=$((tests + 1))
    local got
    got=$(scripts/lib/base-branch.sh 2>&1) || true
    [ "$got" = "$2" ] || flunk "the base of $1: expected $2, got $got"
}
push() { git update-ref "refs/remotes/origin/$1" HEAD; }
fresh_repo
based "the default branch" origin/main
git checkout -q -b one
commit one
based "a branch on the default branch" origin/main
push one
based "the same once pushed" origin/main
git checkout -q -b two
based "a stacked branch without commits" origin/one
lines 1001 'use a::b;' >src/a.rs
commit two
based "a stacked branch" origin/one
push two
based "the same once pushed" origin/one
git checkout -q -b three
commit three
push three
based "a branch on two others" origin/two
lines 1002 'use a::b;' >src/a.rs
expect "S2 in a stacked branch" "src/a.rs:1002 S2" --all
git checkout -q -f two
based "a branch that has another on it" origin/one
git checkout -q --detach three
based "a commit without its branch" origin/two
export EVY_BASE=origin/one
based "a branch with a base by name" origin/one
export EVY_BASE=no-such-ref
based "a base that does not exist" "EVY_BASE is not a commit: no-such-ref"
unset EVY_BASE
git update-ref refs/remotes/origin/main three
based "a branch that is merged" origin/main

# B3
tests=$((tests + 1))
fresh_repo
b3() { scripts/lib/git-hooks.sh 2>"$TMP/out"; }
if b3; then flunk "B3 passed without hooks"; fi
grep -q '  B3: .*prek install.*#b3$' "$TMP/out" || flunk "B3 has the wrong message"
git config hook.prek-managed-pre-commit.command "prek hook"
if b3; then flunk "B3 passed without the pre-push hook"; fi
git config hook.prek-managed-pre-push.command "prek hook"
b3 || flunk "B3 failed with the hooks in git's config"
fresh_repo
mkdir -p .git/hooks
echo 'exec prek hook' | tee .git/hooks/pre-commit >.git/hooks/pre-push
b3 || flunk "B3 failed with the hooks as files"

# The printer: every rule has a Fix and a Not to print, and one without them is an error.
tests=$((tests + 1))
print() { (. "$ROOT/scripts/lib/common.sh" && RULES_DOC=${2:-$ROOT/docs/rules.md} && tr '|' "$SEP" <<<"$1" | print_violations) >"$TMP/out" 2>"$TMP/err"; }
ids=$(sed -nE 's/^### ([A-Z][0-9]+)$/\1/p' "$ROOT/docs/rules.md")
print "$(awk '{ print "a.rs|1|" $0 "|what" }' <<<"$ids")" || flunk "a rule of docs/rules.md has no Fix or no Not: $(cat "$TMP/err")"
diff <(sort <<<"$ids") <(sed -E 's/^a\.rs:1  ([A-Z][0-9]+): what\. .*/\1/' "$TMP/out" | sort) >&2 || flunk "a rule is not printed"
well_formed "every rule" <"$TMP/out"
cat >"$TMP/doc.md" <<'END'
### X1

**Why:** a.
**Fix:** one
two.
**Not:** three
four.
**Example:** no

### X2

**Fix:** a.
END
print 'b|10|X1|w
b|9|X1|w
a|11|X1|w' "$TMP/doc.md" || flunk "the printer failed"
diff <(printf '%s  X1: w. Fix: one two. Not: three four. See docs/rules.md#x1\n' a:11 b:9 b:10) "$TMP/out" >&2 || flunk "the printer's lines are wrong"
if print 'a|1|X2|w' "$TMP/doc.md"; then flunk "a rule without a Not was printed"; fi
if print 'a|1|X1|w' "$TMP/none.md"; then flunk "a violation was printed without docs/rules.md"; fi

# rules-change <what> <touched file, or empty> [--allow-pin-bumps]: the last commit against its parent.
change() {
    local what=$1 want=$2 got status=0
    shift 2
    tests=$((tests + 1))
    commit change
    scripts/rules-change.sh --base HEAD~1 --head HEAD "$@" >"$TMP/out" 2>&1 || status=$?
    got=$(sed -nE 's/^  ([^ ]+).*/\1/p' "$TMP/out")
    [ "$got" = "$want" ] || flunk "$what: expected [$want], got [$(cat "$TMP/out")]"
    [ "$status" = "$([ -z "$want" ] && echo 0 || echo 1)" ] || flunk "$what: exit status $status"
}

A=$(printf 'a%.0s' {1..40})
B=$(printf 'b%.0s' {1..40})
fresh_repo
mkdir -p crates/a .claude/hooks
printf '[workspace.lints.clippy]\nall = "deny"\n\n[workspace.dependencies]\nserde = "1"\n' >Cargo.toml
printf '[package]\nname = "a"\n\n[lints]\nworkspace = true\n' >crates/a/Cargo.toml
printf 'COVERAGE_FLOOR=91\nPREK_VERSION=1\n' >scripts/versions.env
printf 'steps:\n  - uses: actions/checkout@%s # v7.0.1\n' "$A" >.github/workflows/pins.yml
printf 'repos:\n  - repo: a\n    rev: %s  # frozen: v1.0.0\n' "$A" >.pre-commit-config.yaml
commit rules
echo 'fn a() {}' >src/a.rs
change "code" ""
printf '[workspace.lints.clippy]\nall = "deny"\n\n[workspace.dependencies]\nserde = "2"\n' >Cargo.toml
change "a dependency" ""
printf '[workspace.lints.clippy]\nall = "warn"\n\n[workspace.dependencies]\nserde = "2"\n' >Cargo.toml
change "a workspace lint" "Cargo.toml"
printf '[package]\nname = "a"\n' >crates/a/Cargo.toml
change "a crate without lints" "crates/a/Cargo.toml"
mkdir crates/b crates/c
printf '[package]\nname = "b"\n\n[lints]\nworkspace = true\n' >crates/b/Cargo.toml
change "a new crate" ""
printf '[package]\nname = "c"\n' >crates/c/Cargo.toml
change "a new crate without lints" "crates/c/Cargo.toml"
# What makes cargo leave tests out.
manifest() { printf '[package]\nname = "a"\n%s\n[lints]\nworkspace = true\n' "$1" >crates/a/Cargo.toml; }
manifest '
[[test]]
name = "a"
path = "tests/a.rs"
'
change "a lint table back, with a test target" "crates/a/Cargo.toml"
manifest '
[[test]]
name = "b"
path = "tests/a.rs"
'
change "a test target with another name" ""
for setting in 'test = false' 'harness = false' 'required-features = ["a"]'; do
    for table in '[[test]]' '[[bench]]' '[[example]]' '[[bin]]' '[lib]'; do
        manifest "
$table
name = \"b\"
$setting"
        change "$table with $setting" "crates/a/Cargo.toml"
    done
done
manifest 'autotests = false'
change "no test found by its file" "crates/a/Cargo.toml"
manifest ''
change "a test setting removed" "crates/a/Cargo.toml"
printf 'lib.test = false\n[package]\nname = "a"\n[lints]\nworkspace = true\n' >crates/a/Cargo.toml
change "a target written inline" "crates/a/Cargo.toml"
printf 'COVERAGE_FLOOR=91\nPREK_VERSION=2\n' >scripts/versions.env
change "a tool version" ""
for file in README.md Cargo.lock .env.example .gitignore scripts/dev-two-hosts.sh scripts/fetch-classifier.sh \
    config/new.json docs/new.md; do
    echo '# changed' >>"$file"
    change "$file" ""
done
printf 'COVERAGE_FLOOR=90\nPREK_VERSION=2\n' >scripts/versions.env
change "a floor" "scripts/versions.env"
for file in clippy.toml rustfmt.toml deny.toml scripts/rules.sh scripts/rules-test.sh scripts/new.sh \
    scripts/lib/new.awk scripts/check.sh scripts/layers.sh scripts/layers.json .claude/new new.toml a/b/clippy.toml a/ruff.toml \
    .claude/settings.json .claude/hooks/a.sh AGENTS.md CLAUDE.md docs/rules.md .github/dependabot.yml \
    ruff.toml biome.json rust-toolchain.toml .cargo/config.toml crates/a/.cargo/config.toml .config/nextest.toml \
    crates/test-support/src/environment.rs \
    scripts/manual-tests.json; do
    mkdir -p "$(dirname "$file")"
    echo '# changed' >>"$file"
    change "$file" "$file"
done

pin() { printf 'steps:\n  - uses: %s # %s\n' "$1" "$2" >.github/workflows/pins.yml; }
pin "actions/checkout@$B" v8.0.0
change "a pin bump by someone else" ".github/workflows/pins.yml"
pin "actions/checkout@$A" v9.0.0
change "a pin bump by Dependabot" "" --allow-pin-bumps
pin "other/checkout@$B" v9.0.0
change "another action" ".github/workflows/pins.yml" --allow-pin-bumps
pin "other/checkout@main" v9.0.0
change "a branch as a pin" ".github/workflows/pins.yml" --allow-pin-bumps
printf 'repos:\n  - repo: a\n    rev: %s  # frozen: v2.0.0\n' "$B" >.pre-commit-config.yaml
change "a hook bump by Dependabot" "" --allow-pin-bumps
printf 'repos:\n  - repo: b\n    rev: %s  # frozen: v2.0.0\n' "$A" >.pre-commit-config.yaml
change "another hook" ".pre-commit-config.yaml" --allow-pin-bumps
printf '[toolchain]\nchannel = "1.2.3"\n' >rust-toolchain.toml
change "a toolchain" "rust-toolchain.toml"
printf '[toolchain]\nchannel = "1.3.0"\n' >rust-toolchain.toml
change "a toolchain bump by someone else" "rust-toolchain.toml"
printf '[toolchain]\nchannel = "1.4.0"\n' >rust-toolchain.toml
change "a toolchain bump by Dependabot" "" --allow-pin-bumps
printf '[toolchain]\nchannel = "nightly"\n' >rust-toolchain.toml
change "another toolchain" "rust-toolchain.toml" --allow-pin-bumps

# Names from a pull request are untrusted: they are listed quoted, on one line each.
odd=$'.github/a\n::error::b $(touch ran)'
echo a >"$odd"
echo a >'.github/-rf'
change "odd names" ".github/-rf
\$'.github/a\\n::error::b"
[ ! -e ran ] || flunk "a file name was run"
if scripts/rules-change.sh --base HEAD~1 --head --all >/dev/null 2>&1; then flunk "an option passed as a commit"; fi
echo '# changed' >>scripts/rules.sh
change "a rule change from Dependabot's branch" "scripts/rules.sh" --allow-pin-bumps

# The ids: AGENTS.md lists the rules of docs/rules.md and marks the same ones as review only, and a
# message's link has its heading. GitHub makes the anchor #c1 from a heading that is just `C1`.
tests=$((tests + 1))
cd "$ROOT"
same() {
    diff <(echo "$2") <(echo "$3") >&2 || flunk "$1"
}
headings=$(sed -nE 's/^### ([A-Z][0-9]+)$/\1/p' docs/rules.md)
same "AGENTS.md and docs/rules.md have different ids" "$headings" \
    "$(sed -nE 's/^- \[([A-Z][0-9]+)\]\(docs\/rules\.md#.*/\1/p' AGENTS.md)"
same "a link in AGENTS.md has another id's anchor" "" \
    "$(sed -nE 's/^- \[([A-Z][0-9]+)\]\(docs\/rules\.md#([a-z0-9]+)\).*/\1 \2/p' AGENTS.md | awk 'tolower($1) != $2')"
same "AGENTS.md and docs/rules.md mark different rules as review only" \
    "$(awk '/^### /{ id = $2 } /^\*\*Checked by:\*\* review/ { print id }' docs/rules.md)" \
    "$(sed -nE 's/^- \[([A-Z][0-9]+)\][^ ]* \(r\).*/\1/p' AGENTS.md)"
for file in .github/workflows/rules.yml .github/workflows/rules-change.yml AGENTS.md docs/rules.md scripts/rules.sh scripts/rules-change.sh; do
    same "$file has another name for the label" "rules-change" "$(tr -s '\n# ' ' ' <"$file" |
        grep -oE "labels\.\*\.name, '[^']+'|\`[^\` ]+\\\\?\` label" | sed -E "s/.*, '//; s/ label$//; s/[\`'\\\\]//g" | sort -u)"
done
statements=$(awk '/^### /{ id = $2 } id && /^\*\*.*\*\*$/ { print id " " substr($0, 3, length($0) - 4); id = "" }' docs/rules.md)
same "AGENTS.md and docs/rules.md word a rule differently" "$statements" \
    "$(sed -nE 's/^- \[([A-Z][0-9]+)\]\([^)]*\) (\(r\) )?(.*)/\1 \3/p' AGENTS.md)"

# states <id> <what> <the limit the check has>: the rule's statement gives the same number.
states() {
    same "docs/rules.md and the check have another limit for $2 ($1)" "$3" \
        "$(sed -nE "s/^$1 (.*[^0-9,])?([0-9][0-9,]*) lines.*/\2/p" <<<"$statements" | tr -d ,)"
}
states C3 "a module header" "$(sed -nE 's/^ *max_header_lines = ([0-9]+)$/\1/p' scripts/lib/rules.awk)"
states T7 "an inline test module" "$(sed -nE 's/^ *max_test_module_lines = ([0-9]+)$/\1/p' scripts/lib/rules.awk)"
states S1 "a function" "$(sed -nE 's/^too-many-lines-threshold = ([0-9]+)$/\1/p' clippy.toml)"
states S2 "a file" "$(sed -nE 's/^MAX_FILE_LINES=([0-9]+)$/\1/p' scripts/rules.sh)"

finish
