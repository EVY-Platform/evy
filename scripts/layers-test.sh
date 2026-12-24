#!/usr/bin/env bash
# Test scripts/layers.sh on throwaway module trees: L1 to L4 must each fire on the failing
# examples and nowhere else. No build, no network.
#
#   scripts/layers-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# A git hook that runs this must not point it at the real repository.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
REPO=$TMP/repo
failures=0
tests=0

flunk() {
    echo "layers-test: $*" >&2
    failures=$((failures + 1))
}

# A clean tree. The host has low < middle < high, and high is a cycle of two files that is listed.
fresh() {
    cd "$TMP"
    rm -rf "$REPO"
    mkdir -p "$REPO"/{scripts/lib,crates/evy-contracts,crates/evy-host/src/{high,api},crates/evy-desktop/src}
    cd "$REPO"
    git init -q
    cp "$ROOT/scripts/layers.sh" scripts/
    cp "$ROOT"/scripts/lib/{source-lines,layers}.awk scripts/lib/
    host lib.rs 'pub mod low; pub mod middle; pub mod high;'
    host low.rs 'pub struct Low;'
    host middle.rs 'use crate::low::Low;'
    host high/mod.rs 'mod step; use crate::middle::Middle; fn run() { step::go() }'
    host high/step.rs 'use super::High;'
    desktop lib.rs 'mod view; use evy_host::api::Command;'
    desktop main.rs 'use evy_host::high::High;'
    cat >scripts/layers.json <<'JSON'
{
  "order": [
    { "module": "low", "why": "a" },
    { "module": "middle", "why": "a" },
    { "module": "high", "why": "a" }
  ],
  "cycles": [
    { "crate": "evy-host",
      "modules": ["high::step", "high"], "hub": "high", "edges": [], "why": "a" }
  ],
  "desktop": [
    { "path": "api", "why": "a" },
    { "path": "high::High", "why": "a" }
  ]
}
JSON
    cat >Cargo.toml <<'TOML'
[workspace.dependencies]
evy-contracts = { path = "crates/evy-contracts" }
evy-host = { path = "crates/evy-host" }
helper = { path = "crates/helper", version = "1" }
serde = { version = "1", features = ["derive"] }
TOML
    manifest contracts '[dependencies]
serde.workspace = true # not evy-host
[dev-dependencies]
serde = { workspace = true }'
    manifest desktop '[dependencies]
evy-contracts.workspace = true
evy-host = { workspace = true }
serde.workspace = true
[dev-dependencies]
helper.workspace = true
evy-host = { workspace = true, features = ["test-support"] }'
}

# host <file> <text>, desktop <file> <text>, manifest <crate> <text>: writes a file of a crate.
host() { printf '%s\n' "$2" >"crates/evy-host/src/$1"; }
manifest() { printf '[package]\nname = "a"\n\n%s\n' "$2" >"crates/evy-$1/Cargo.toml"; }
desktop() { printf '%s\n' "$2" >"crates/evy-desktop/src/$1"; }

# layers <jq filter>: changes the layers file, one entry on each line.
layers() {
    jq "$1" scripts/layers.json | jq -r '"{\"order\": [", (.order | map(tojson) | join(",\n")), "], \"cycles\": [",
        (.cycles | map(tojson) | join(",\n")), "], \"desktop\": [", (.desktop | map(tojson) | join(",\n")), "]}"' >"$TMP/layers.json"
    cp "$TMP/layers.json" scripts/layers.json
}

# expect <what> <"file:line id" lines, or empty> [<text a message has>]
expect() {
    local what=$1 want=$2 text=${3:-} got status=0
    tests=$((tests + 1))
    scripts/layers.sh >"$TMP/out" 2>"$TMP/err" || status=$?
    got=$(sed -E 's/^crates\/evy-//; s/^([^ ]+)  ([A-Z][0-9]+): .*/\1 \2/' "$TMP/out")
    diff <(echo "$want") <(echo "$got") >&2 ||
        flunk "$what: expected the lines marked <, got the ones marked > $(cat "$TMP/err")"
    [ "$status" = "$([ -z "$want" ] && echo 0 || echo 1)" ] || flunk "$what: exit status $status"
    if grep -vE '^[^ :]+:[0-9]+  ([A-Z][0-9]+): .+\. Fix: .+\. Not: .+\. See docs/rules\.md#[a-z][0-9]+$' "$TMP/out"; then
        flunk "$what: a line has the wrong shape"
    fi
    grep -qF -- "$text" "$TMP/out" || [ -z "$text" ] || flunk "$what: no message has [$text]: $(cat "$TMP/out")"
}

# refused <what>: the script stops with an error of its own.
refused() {
    tests=$((tests + 1))
    if scripts/layers.sh >"$TMP/out" 2>"$TMP/err"; then flunk "$1 passed"; fi
    if [ -s "$TMP/out" ] || ! grep -q '^layers: ' "$TMP/err"; then flunk "$1: $(cat "$TMP/out" "$TMP/err")"; fi
}

fresh
expect "a clean tree" ""

# L1
manifest contracts '[dependencies]
serde.workspace = true
evy-host.workspace = true

[dev-dependencies]
helper = { workspace = true, features = ["a"] }
other = { path = "../other" }

[build-dependencies]
renamed = { package = "evy-host", version = "1" }

[target."cfg(unix)".dependencies]
"evy-host" = { workspace = true }

[dev-dependencies.evy-test-support]
workspace = true

[dependencies.moved]
version = "1"
path = "../moved"'
expect "L1 every kind of dependency on the workspace" "$(printf 'contracts/Cargo.toml:%s L1\n' 6 9 10 13 16 18 23)" \
    "evy-contracts depends on evy-host, a crate of the workspace"

# L2
fresh
host low.rs 'pub struct Low;
use crate::middle::Middle;'
expect "L2 an upward import" "host/src/low.rs:2 L2
host/src/low.rs:2 L3" "low imports middle, and middle is above low"
fresh
host low.rs 'fn a() {
    crate::high::step::go();
}'
expect "L2 an upward path in code" "host/src/low.rs:2 L2
host/src/low.rs:2 L3" "low imports high::step, and high is above low"
fresh
host middle.rs 'use crate::Root;'
expect "L2 an import of the crate root" "host/src/middle.rs:1 L2" "middle imports lib"
fresh
host extra.rs ''
expect "L2 a module without a place" "host/src/extra.rs:1 L2" "module extra has no place"
fresh
rm crates/evy-host/src/middle.rs
host high/mod.rs 'mod step; fn run() { step::go() }'
expect "L2 a place without a module" "scripts/layers.json:4 L2" "the order lists middle"

fresh
host middle.rs '#[path = "elsewhere.rs"]
mod inner;'
expect "L2 a module in another place" "host/src/middle.rs:2 L2" "#[path] puts"
host middle.rs '#[cfg_attr(unix, path = "elsewhere.rs")]
pub(crate) mod inner;'
expect "L2 the same on one system" "host/src/middle.rs:2 L2"
host middle.rs '#[cfg(test)]
#[path = "elsewhere.rs"]
mod inner;
#[path = "elsewhere.rs"]
#[cfg(test)]
mod other;
#[route(path = "a")]
fn a() {}
mod plain;'
expect "L2 the same in the tests" ""

# How a path is written. Each of these is one import of high from middle, on the line given.
upward() {
    fresh
    host high/mod.rs 'mod step; fn run() { step::go() }'
    host middle.rs "$2"
    expect "$1" "host/src/middle.rs:$3 L2"
}
upward "a use tree over several lines" 'use crate::{
    low::{self, Low},
    high::{
        self,
        High as H,
    },
};' 4
upward "a nested tree with a glob" 'use crate::{low::{Low, a::{b, c}}, high::*};' 1
upward "a path from super" 'use super::high::High;' 1
upward "a path from super in an inner module" 'mod inner {
    struct A {}
    use super::super::high::High;
}' 3
upward "a path from self" 'use self::super::high::High;' 1
upward "a visible use" 'pub(crate) use crate::high::High;' 1
upward "a renamed crate path" 'use crate::low as l;
use crate::high as h;
fn a() { h::go(); l::go(); }' 2
upward "a macro body" "$(
    cat <<'END'
macro_rules! a { () => { $crate::high::go() } }
END
)" 1
upward "a path in a type" 'struct A<T>(Vec<T>, crate::high::High);' 1
upward "a use after a skipped item" '#[cfg(test)]
pub(crate) const A: B<C, D> = B { a: [1, 2] };
use crate::high::High;' 3
upward "what is built when the test support is not" '#[cfg(not(feature = "test-support"))]
use crate::high::High;' 2
upward "what is built for the tests or on a system" '#[cfg(any(test, unix))]
use crate::high::High;' 2
upward "what another feature builds" '#[cfg(feature = "test")]
use crate::high::High;' 2
upward "after a module in braces" 'mod inner { fn a() { if b {} } }
use self::super::high::High;' 2

# What is no import.
ignored() {
    fresh
    host low.rs "$2"
    expect "$1" ""
}
ignored "imports of the tests" '#[cfg(test)]
use crate::high::{High, step::{self}};
#[cfg(test)]
mod tests {
    use crate::high::High;
    fn a() { crate::middle::b() }
}
struct A {
    #[cfg(test)]
    a: Map<crate::high::High, crate::middle::Middle>,
    b: u8,
}
#[cfg(all(test, unix))]
#[derive(Debug)]
fn a<A, B>(b: [u8; 2]) -> C { crate::high::go() }
#[cfg(any(test, feature = "test-support"))]
impl A { fn b() { crate::high::go(); } }
#[cfg(feature = "test-support")]
pub use crate::high::High;
fn c() {
    #[cfg(test)]
    crate::high::go(A { a: 1 });
}'
ignored "comments and strings" "$(
    cat <<'END'
// use crate::high::High;
/* use crate::high::High; */
/// [`crate::high::High`]
const A: &str = "crate::high::High";
const B: &str = r#"
use crate::high::High;
"#;
END
)"
ignored "names that only look alike" 'use other::high::High;
fn a(high: High) { Low::high::<u8>(); self.high.go(); b.crate_high::<A>(); }'
fresh
host low.rs '#[cfg(test)]
mod tests;'
mkdir crates/evy-host/src/low
host low/tests.rs 'mod more; use crate::high::High;'
mkdir crates/evy-host/src/low/tests
host low/tests/more.rs 'use crate::middle::Middle;'
expect "the files of a test module" ""
host low.rs 'mod tests;'
expect "the same files outside the tests" "host/src/low/tests.rs:1 L2
host/src/low/tests/more.rs:1 L2"
host low/tests.rs '#![cfg(test)]
use crate::high::High;'
expect "a file that is only for the tests" ""
fresh
mkdir crates/evy-host/src/bin
host bin/tool.rs 'use crate::high::High;'
expect "a binary" ""

# L3
fresh
mkdir crates/evy-host/src/low
host low.rs 'mod a; mod b;'
host low/a.rs '
use super::b::B;'
host low/b.rs 'use crate::low::a::A;'
expect "L3 a new cycle of two" "host/src/low/a.rs:2 L3" "2 modules import each other in a cycle scripts/layers.json does not list (low::a -> low::b -> low::a"
host low/b.rs ''
expect "L3 one way only" ""
fresh
desktop lib.rs 'mod view; use evy_host::api::Command; fn a() { view::draw() }'
desktop view.rs 'use crate::App;'
expect "L3 in another crate, with its root" "desktop/src/lib.rs:1 L3" "(lib -> view -> lib"
# Each awk walks an array in an order of its own, so one crate could be right by chance.
fresh
want=""
for n in 1 2 3 4 5 6 7 8; do
    mkdir -p "crates/evy-x$n/src"
    echo 'mod view; fn a() { view::draw() }' | tee "crates/evy-x$n/src/lib.rs" >"crates/evy-x$n/src/main.rs"
    echo 'use crate::App;' >"crates/evy-x$n/src/view.rs"
    want+="${want:+$'\n'}x$n/src/lib.rs:1 L3"
done
expect "L3 in crates with a library and a binary" "$want" "(lib -> view -> lib"
fresh
mkdir -p crates/evy-tool/src
echo 'mod view; fn main() { view::draw() }' >crates/evy-tool/src/main.rs
echo 'use crate::App;' >crates/evy-tool/src/view.rs
expect "L3 in a crate with a binary only" "tool/src/main.rs:1 L3" "(lib -> view -> lib"
fresh
desktop lib.rs 'mod app; use evy_host::api::Command; fn a() { app::draw() }'
desktop app.rs 'use crate::App;'
layers '.cycles += [{crate: "evy-desktop", hub: "lib", modules: ["lib", "app"], edges: [], why: "a"}]'
expect "L3 a listed cycle with the root" ""
fresh
mkdir crates/evy-host/src/bin
host bin/tool.rs '#[cfg(test)]
mod middle;'
host bin/check.rs '#![cfg(test)]'
host middle.rs 'use crate::high::High;'
expect "a binary's test modules are not the library's" "host/src/middle.rs:1 L2
host/src/middle.rs:1 L3"
fresh
host high/more.rs 'use super::High;'
host high/mod.rs 'mod step; mod more; fn run() { step::go(); more::go() }'
expect "L3 a listed cycle that grew" "host/src/high/more.rs:1 L3" "3 modules import each other in a cycle scripts/layers.json does not list (high::more -> high -> high::more"
fresh
host high/step.rs ''
expect "L3 a listed cycle that is gone" "scripts/layers.json:9 L3" "the listed cycle of evy-host (high, high::step) is not there as listed"
layers '.cycles = []'
expect "L3 no cycle, and none listed" ""

# The edges inside a listed cycle. Its hub is high; step and more are two others.
steps() {
    fresh
    host high/mod.rs 'mod step; mod more; fn run() { step::go(); more::go() }'
    host high/step.rs 'use super::High;'
    host high/more.rs 'use super::High;'
    layers '.cycles[0].modules += ["high::more"]'
}
steps
expect "L3 the hub's own edges" ""
host high/step.rs 'use super::High;
use super::more::More;'
expect "L3 an edge between two steps" "host/src/high/step.rs:2 L3" "high::step imports high::more, which scripts/layers.json does not list"
layers '.cycles[0].edges = [{from: "high::step", to: "high::more", why: "a"}]'
expect "L3 a listed edge" ""
host high/more.rs 'use super::{High, step::Step};'
expect "L3 the way back is another edge" "host/src/high/more.rs:1 L3" "high::more imports high::step"
steps
layers '.cycles[0].edges = [{from: "high::step", to: "high::more", why: "a"}]'
expect "L3 a listed edge that is gone" "scripts/layers.json:6 L3" "the listed edge high::step to high::more is not there"

# L4
fresh
desktop view.rs 'use evy_host::{
    api::{self, View},
    config::Settings,
};
fn a() { evy_host::store::open(); evy_host::high::High::start(); }'
expect "L4 paths that are not listed" "desktop/src/view.rs:3 L4
desktop/src/view.rs:5 L4" "the desktop uses evy_host::config::Settings"
for text in 'use evy_host::*;' 'use evy_host as host;' 'use evy_host::high::Higher;' 'use evy_host::high;' \
    'extern crate evy_host;' 'use ::evy_host::apis::A;'; do
    fresh
    desktop view.rs "$text"
    expect "L4 $text" "desktop/src/view.rs:1 L4"
done
fresh
desktop view.rs '#[cfg(test)]
mod tests { use evy_host::store::Store; }
use evy_host::api::*;'
expect "L4 the tests" ""
desktop main.rs 'use evy_host::api::Command; use evy_host::store::Store;'
expect "L4 the binary, and a listed path nothing uses" "desktop/src/main.rs:1 L4
scripts/layers.json:13 L4" "evy-desktop no longer uses evy_host::high::High"

fresh
manifest desktop '[dependencies]
evy-host.workspace = true
helper.workspace = true
renamed = { package = "evy-host", path = "../evy-host" }

[target."cfg(unix)".dependencies.evy-extra]
path = "../extra"

[dev-dependencies]
evy-test-support.workspace = true'
expect "L4 another crate of the workspace" "desktop/Cargo.toml:6 L4
desktop/Cargo.toml:7 L4
desktop/Cargo.toml:9 L4" "the desktop depends on helper"
fresh
host api.rs 'pub mod views;
use crate::low::Low;
pub(crate) use crate::low::Low as L;
#[cfg(test)]
pub use crate::low::Low as M;
pub struct Api(Low);'
layers '.order += [{module: "api", why: "a"}]'
expect "L4 an api of its own" ""
host api.rs 'pub mod views;
pub use crate::low::Low;'
host api/views.rs 'pub mod inner {
    pub use crate::low::{
        Low,
    };
}'
expect "L4 an api that passes on what is below" "host/src/api.rs:2 L4
host/src/api/views.rs:2 L4" "api passes on another module"
host api.rs ''
host api/views.rs ''
host middle.rs 'pub use crate::low::Low;'
expect "L4 the same in another module" ""

# The layers file.
fresh
layers '.order[1].why = ""'
refused "an entry without a reason"
fresh
layers 'del(.desktop[0].path)'
refused "an entry without a name"
fresh
layers 'del(.cycles[0].hub)'
refused "a cycle without a hub"
fresh
layers '.cycles[0].edges = [{from: "high", to: "high::step", why: ""}]'
refused "an edge without a reason"
fresh
rm crates/evy-contracts/Cargo.toml
refused "a tree without the contracts"
fresh
echo '{' >scripts/layers.json
refused "a broken layers file"
fresh
rm -r crates
refused "a tree without sources"

# The ids and the files the messages name.
tests=$((tests + 1))
cd "$ROOT"
for id in L1 L2 L3 L4; do
    sed -n "/^### $id\$/,/^### /p" docs/rules.md >"$TMP/rule"
    grep -q '^\*\*Checked by:\*\*.*scripts/layers.sh' "$TMP/rule" ||
        flunk "docs/rules.md does not say that scripts/layers.sh checks $id"
done

[ "$failures" = 0 ] || {
    echo "layers-test: $failures failures" >&2
    exit 1
}
echo "layers-test: $tests tests passed with $(awk --version 2>&1 | sed -n 1p)"
