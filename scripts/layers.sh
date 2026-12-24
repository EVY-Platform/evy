#!/usr/bin/env bash
# The layers of docs/rules.md: which module may import which (L1 to L4). No build, no network.
#
#   scripts/layers.sh
#
# Reads the Rust files under crates/*/src in the working tree, and what scripts/layers.json allows.
# Prints one line per violation, in the shape of scripts/rules.sh, and exits with 1 when there is
# any.
#
#   L1  evy-contracts depends on no crate of the workspace, not even for its tests or its build.
#   L2  Inside evy-host, a module imports only modules lower in `order`. Files of one top-level
#       module may import each other: L3 covers them. Each top-level module has a place in it.
#   L3  In every crate, no modules import each other in a cycle but the ones in `cycles`, each
#       with exactly those members. One of them is its `hub`: it may import the others and they it.
#       Every other import inside the cycle is in `edges`. What is gone has to leave the lists.
#   L4  evy-desktop uses only the paths of evy-host in `desktop`, and it uses all of them. So that
#       nothing gets round the list, evy-host and evy-contracts are its only crates of the
#       workspace outside its tests, and the host's api has no `pub use`.
#
# An import is a `use`, or a path in the code (`crate::a::b()`). It counts for the file whose module
# it names. A `mod a;` is none, and neither is anything only the tests or the `test-support` feature
# build. Each module is one file; a `mod a { }` belongs to its file, and #[path] is refused.
#
# Not covered: a call of another file's method on a type both may name is no import, so the steps of
# the engine use each other's `Core` methods unseen, and imports to and from the hub are not listed.
# The binaries beside a library (src/bin, and src/main.rs) get no L2 and no L3, because nothing
# imports them; in a crate without src/lib.rs, src/main.rs is the root. A new crate gets only L3. The desktop's tests/ are outside L4.
#
# scripts/layers-test.sh has a failing and a passing example of each.
set -euo pipefail
export LC_ALL=C

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
# shellcheck source=scripts/lib/common.sh
. "$ROOT/scripts/lib/common.sh"

[ $# = 0 ] || fail "usage: $0"
require_tools git awk jq

# L1, and the part of L4 about crates. Prints the crates of the workspace that a manifest depends
# on: by path, by name, or through an entry of the workspace's own table that has a path.
check_manifests() {
    local manifests=() file
    for file in Cargo.toml crates/evy-contracts/Cargo.toml crates/evy-desktop/Cargo.toml; do
        [ -f "$file" ] || fail "no $file"
        manifests+=("$file")
    done
    awk -v SEP="$SEP" '
        function dependency(name, text) {
            gsub(/["\047 \t]/, "", name)
            if (text ~ /(^|[ \t,{.])path[ \t]*=/ || (name " " text) ~ /(^|["\047 ])evy[-_]/) here = 1
            else here = (FILENAME != "Cargo.toml" && name in is_local)
            if (!here) return
            if (FILENAME == "Cargo.toml") { is_local[name] = 1; return }
            if ((FILENAME, table, name) in seen) return
            seen[FILENAME, table, name] = 1
            if (FILENAME ~ /contracts/) print FILENAME SEP FNR SEP "L1" SEP "evy-contracts depends on " name ", a crate of the workspace"
            else if (table !~ /dev-dependencies/ && name != "evy-host" && name != "evy-contracts")
                print FILENAME SEP FNR SEP "L4" SEP "the desktop depends on " name ", a crate of the workspace: get what it needs from evy_host::api"
        }
        FNR == 1 { table = "" }
        { sub(/^[ \t]+/, ""); sub(/(^|[ \t])#.*$/, "") }
        /^\[/ {
            table = $0; one = ""
            gsub(/^\[+|\]+[ \t]*$/, "", table)
            # [dependencies.a] is the entry a.
            if (match(table, /dependencies[ \t]*\./)) {
                one = substr(table, RSTART + RLENGTH)
                table = substr(table, 1, RSTART + 11)
                dependency(one, "")
            }
            next
        }
        table !~ /dependencies$/ || $0 == "" { next }
        one != "" { dependency(one, $0); next }
        {
            name = $0; sub(/[ \t]*[=.].*$/, "", name)
            dependency(name, substr($0, length(name) + 1))
        }' "${manifests[@]}"
}

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
cd "$ROOT"

git -c core.quotePath=false ls-files --cached --others --exclude-standard -- 'crates/*/src/*.rs' | sort -u |
    existing >"$TMP/files"
[ -s "$TMP/files" ] || fail "no Rust files under crates/*/src"

jq -e '
    [(.order[] | .module, .why), (.desktop[] | .path, .why), (.cycles[] | .crate, .why, .hub, .modules[]),
        (.cycles[].edges[] | .from, .to, .why)]
    | all(type == "string" and . != "")
' scripts/layers.json >/dev/null || fail "scripts/layers.json needs a name and a why for every entry"

# The entries, each with the line scripts/layers.json has it on.
jq -r --arg sep "$SEP" --rawfile text scripts/layers.json '
    def squeezed: gsub("[ \\t]"; "");
    ($text | squeezed | split("\n")) as $lines
    | def line_of($key; $n): [$lines | to_entries[] | select(.value | contains($key | squeezed)) | .key + 1][$n] // 1;
    (.order[] | ["order", line_of("\"module\":\(.module | tojson)"; 0), .module]),
    (.cycles | to_entries[] | (.key + 1) as $n
        | ["cycle", line_of("\"modules\":"; .key), .value.crate, .value.hub, (.value.modules | sort | join(", "))],
        (.value.edges[] | ["edge", line_of("\"from\":\(.from | tojson),\"to\":\(.to | tojson)"; 0), $n, .from, .to])),
    (.desktop[] | ["desktop", line_of("\"path\":\(.path | tojson)"; 0), .path])
    | map(tostring) | join($sep)' scripts/layers.json >"$TMP/layers"

check_manifests >"$TMP/found"
awk -v changed=/dev/null -v files="$TMP/files" -v layers="$TMP/layers" \
    -f scripts/lib/source-lines.awk -f scripts/lib/imports.awk -f scripts/lib/layers.awk >>"$TMP/found"
[ -s "$TMP/found" ] || exit 0
print_violations <"$TMP/found"
exit 1
