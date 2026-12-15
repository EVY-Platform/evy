#!/usr/bin/env bash
# Download the CatBoost model library pinned for this platform in
# config/contracts/permission-classifier.json and check its SHA-256 against the pin.
#
#   scripts/fetch-classifier.sh [DIR]
#
# DIR defaults to the contract's `fetch.dir` in Cargo's target directory (CARGO_TARGET_DIR, else
# the contract's `fetch.target` in the repository: target/classifier), where the host's tests
# look for it. A host loads it from `classifier` in its data directory
# (config/host.json): pass that folder as DIR to install it there. A file already present with
# the pinned digest is kept; one with another digest is replaced. Nothing is loaded or run.

set -euo pipefail

EVY_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
CONTRACT=$EVY_ROOT/config/contracts/permission-classifier.json

fail() {
    echo "fetch-classifier: $*" >&2
    exit 1
}

command -v jq >/dev/null || fail "jq is required on PATH"
command -v curl >/dev/null || fail "curl is required on PATH"

sha256() {
    if command -v sha256sum >/dev/null; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        fail "sha256sum or shasum is required on PATH"
    fi
}

system=$(uname -s)
machine=$(uname -m)
pinned=$(jq -c --arg s "$system" --arg m "$machine" \
    '[.libraries[] | select(.uname.system == $s and (.uname.machines | index($m)))]' \
    "$CONTRACT") || fail "reading $CONTRACT"
[ "$(jq 'length' <<<"$pinned")" = 1 ] ||
    fail "no single library is pinned for $system $machine in $CONTRACT"
file=$(jq -r '.[0].file' <<<"$pinned")
source=$(jq -r '.[0].source' <<<"$pinned")
digest=$(jq -r '.[0].sha256' <<<"$pinned")
case $file in
*/* | .* | "") fail "the pinned file name $file is not a plain name" ;;
esac
case $source in
https://*) ;;
*) fail "the pinned source of $file is not https" ;;
esac

if [ $# -gt 1 ]; then
    fail "usage: $0 [DIR]"
elif [ $# = 1 ]; then
    dir=$1
else
    cargo_target=${CARGO_TARGET_DIR:-$EVY_ROOT/$(jq -r '.fetch.target' "$CONTRACT")}
    dir=$cargo_target/$(jq -r '.fetch.dir' "$CONTRACT")
fi
mkdir -p "$dir"
target=$dir/$file

if [ -f "$target" ] && [ "$(sha256 "$target")" = "$digest" ]; then
    echo "fetch-classifier: $target is present and matches its pin"
    exit 0
fi

partial=$(mktemp "$dir/.fetch.XXXXXX")
trap 'rm -f "$partial"' EXIT
curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    --retry 3 --output "$partial" "$source" || fail "downloading $file failed"
actual=$(sha256 "$partial")
[ "$actual" = "$digest" ] ||
    fail "$file has SHA-256 $actual, but $CONTRACT pins $digest; nothing was installed"
chmod 0644 "$partial"
mv -f "$partial" "$target"
trap - EXIT
echo "fetch-classifier: installed $target (SHA-256 $digest)"
