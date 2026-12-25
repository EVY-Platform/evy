#!/usr/bin/env bash
# What "latest" is, for every check of the programs EVY installs: the releases their official
# installers would install now, asked where `newest` in config/install/<tool>.json says, as EVY itself
# does (crates/evy-host/src/deps/system/published.rs). A lookup that fails is an error, never an older
# answer.
#
#   scripts/latest-runtimes.sh    prints them all, one NAME=value a line
#
# Sourced, it defines a function for each program, which sets the variables it names.
# HERMES_COMMIT is the commit of HERMES_TAG.

LATEST_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

# fetch <url> <file>: --retry covers timeouts, HTTP 429 and server errors, 1, 2, 4 then 8 seconds
# apart or as the server's Retry-After says. No --fail: over HTTP/2, macOS' curl then reports a 429
# as a broken transfer, which it does not retry. Prints where a redirect leads.
fetch() {
    local answer status
    answer=$(curl -sS --connect-timeout 10 --max-time 60 --retry 4 --retry-connrefused \
        --retry-max-time 90 -o "$2" -w '%{http_code} %{redirect_url}' "$1") || answer="no answer"
    status=${answer%% *}
    case "$status" in
        200 | 302) echo "${answer#* }" ;;
        *)
            echo "could not download $1 ($answer)" >&2
            return 1
            ;;
    esac
}

# matching <what> <pattern> <value>: prints the value, or fails when it does not look like one.
matching() {
    if [[ ! $3 =~ ^$2$ ]]; then
        echo "the latest $1 cannot be read: '$3'" >&2
        return 1
    fi
    echo "$3"
}

VERSION_PATTERN='[0-9]+\.[0-9]+\.[0-9]+'

# published <tool> <field>: what `newest` in config/install/<tool>.json says of it.
published() {
    jq -er --arg field "$2" '.newest | (.json // .redirect)[$field]' \
        "$LATEST_ROOT/config/install/$1.json"
}

# latest_json <tool>: the version in the JSON its makers publish.
latest_json() {
    local url pointer answer version
    url=$(published "$1" url) && pointer=$(published "$1" pointer) || return 1
    answer=$(mktemp) || return 1
    if ! fetch "$url" "$answer" >/dev/null ||
        ! version=$(jq -er --arg pointer "$pointer" 'getpath($pointer | split("/")[1:])' "$answer"); then
        echo "the latest $1 cannot be read from $url" >&2
        rm -f "$answer"
        return 1
    fi
    rm -f "$answer"
    matching "$1" "$VERSION_PATTERN" "$version"
}

# npm_package <tool>: its name, as config/install/<tool>.json gives it to npm.
npm_package() {
    jq -er '[.. | objects | .command? | arrays | select(.[0] == "npm") | last] | unique
        | if length == 1 then .[0] else error("not one npm package") end' \
        "$LATEST_ROOT/config/install/$1.json"
}

# within <value> <prefix> <suffix>: what is between them, or fails when the value is not of that form.
within() {
    local part=${1#"$2"}
    part=${part%"$3"}
    if [ -z "$part" ] || [ "$2$part$3" != "$1" ]; then
        echo "'$1' is not '$2...$3'" >&2
        return 1
    fi
    echo "$part"
}

# PI_RELEASES has a folder for each release. PI_PACKAGE is npm's name of Pi, whose folder EVY knows.
latest_pi() {
    local url folder
    url=$(published pi url) && PI_RELEASES=$(within "$url" "" /latest) || return 1
    folder=$(jq -er '[.. | .inside? | arrays | .[] | select(contains("/node_modules/"))] | unique
        | if length == 1 then .[0] else error("not one npm folder") end' \
        "$LATEST_ROOT/config/install/pi.json") || return 1
    PI_PACKAGE=${folder#*/node_modules/}
    PI_VERSION=$(latest_json pi) || return 1
    export PI_RELEASES PI_PACKAGE PI_VERSION
}

latest_pi_acp() {
    PI_ACP_VERSION=$(latest_json pi-acp) || return 1
    export PI_ACP_VERSION
}

latest_chrome_server() {
    CHROME_SERVER_VERSION=$(latest_json chrome-devtools-mcp) || return 1
    export CHROME_SERVER_VERSION
}

# The newest release with a long-term line in the index config/install/node.json names: the one EVY
# installs (newest_long_term in crates/evy-host/src/deps/system/latest.rs).
latest_node() {
    local address index version
    address=$(jq -er '[.. | .latest? | objects | .index] | unique
        | if length == 1 then .[0] else error("not one index") end' \
        "$LATEST_ROOT/config/install/node.json") || return 1
    index=$(mktemp) || return 1
    if ! fetch "$address" "$index" >/dev/null ||
        ! version=$(jq -er 'map(select(.lts | type == "string") | .version | ltrimstr("v")
            | split(".") | map(tonumber)) | max | map(tostring) | join(".")' "$index"); then
        echo "the latest Node.js release with long-term support cannot be read" >&2
        rm -f "$index"
        return 1
    fi
    rm -f "$index"
    NODE_VERSION=$(matching Node.js "$VERSION_PATTERN" "$version") || return 1
    export NODE_VERSION
}

# By the address the release page leads to, which needs no token and has no request limit.
latest_hermes() {
    local url prefix page version refs
    url=$(published hermes url) && prefix=$(published hermes prefix) || return 1
    page=$(fetch "$url" /dev/null) || return 1
    version=$(matching Hermes "$VERSION_PATTERN" "${page#"$prefix"}") || return 1
    HERMES_TAG=v$version
    HERMES_REPOSITORY=$(within "$url" https://github.com/ /releases/latest) || return 1
    # An annotated tag has a second line, `<tag>^{}`, for the commit it is on.
    refs=$(git ls-remote "https://github.com/$HERMES_REPOSITORY" \
        "refs/tags/$HERMES_TAG" "refs/tags/$HERMES_TAG^{}") || return 1
    HERMES_COMMIT=$(matching "Hermes commit" '[0-9a-f]{40}' "$(tail -n 1 <<<"$refs" | cut -f 1)") || return 1
    export HERMES_REPOSITORY HERMES_TAG HERMES_COMMIT
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    set -euo pipefail
    latest_node
    latest_pi
    latest_pi_acp
    latest_hermes
    latest_chrome_server
    for name in NODE_VERSION PI_VERSION PI_ACP_VERSION HERMES_TAG HERMES_COMMIT CHROME_SERVER_VERSION; do
        echo "$name=${!name}"
    done
fi
