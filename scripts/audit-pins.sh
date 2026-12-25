#!/usr/bin/env bash
# Audit the npm and Python packages EVY pins outside Cargo.lock for known vulnerabilities:
#   - Pi and the browser server (config/runtimes/{pi,browser}/install.json), each resolved afresh
#     with everything it depends on, as EVY's installer resolves it;
#   - pi-acp and Hermes, which EVY installs from GitHub source archives: the lock files at the
#     commits config/runtimes/{pi,hermes}/install.json pin. pi-acp's whole lock counts, because
#     its install builds with the development packages; of Hermes', what the install syncs;
#   - the training locks (training/permissions/requirements*.lock).
# None of the audited packages is installed or run: npm and uv only resolve, pip-audit only reads
# the locks. A lock file that cannot be downloaded is an error, never a skipped audit.
#
# Not audited: the build backend (setuptools, wheel) Hermes' pyproject.toml asks for, which
# uv.lock does not list.
#
# A finding fails unless scripts/advisory-exceptions.json lists it, and an exception that matches
# no finding fails too, so it is removed once a pin moves past the advisory. An entry names one
# advisory (`id`, `package`), or several that share its reason (`advisories`); each is matched alone.
#
#   scripts/audit-pins.sh <scratch folder>
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[ $# -eq 1 ] || { echo "usage: $0 <scratch folder>" >&2; exit 1; }
mkdir -p "$1"
work=$(cd "$1" && pwd)
exceptions=$ROOT/scripts/advisory-exceptions.json
toolchain=$ROOT/config/runtimes/toolchain.json

# shellcheck source=scripts/versions.env
. "$ROOT/scripts/versions.env"
# shellcheck source=scripts/lib/python-tool.sh
. "$ROOT/scripts/lib/python-tool.sh"

# audit_npm <name> <install recipe> <package input> <version input>
audit_npm() {
    local name=$1 recipe=$ROOT/$2 pkg ver
    pkg=$(jq -er --arg key "$3" '.inputs[$key]' "$recipe")
    ver=$(jq -er --arg key "$4" '.inputs[$key]' "$recipe")
    echo "auditing $pkg@$ver"
    rm -rf "${work:?}/$name"
    mkdir "$work/$name"
    echo '{ "private": true }' >"$work/$name/package.json"
    npm install --prefix "$work/$name" --package-lock-only --save-exact --ignore-scripts \
        --no-audit --no-fund "$pkg@$ver"
    audit_npm_lock "$name" "$pkg@$ver"
}

# audit_npm_lock <name> <what>: audits the package-lock.json in the scratch folder <name>.
audit_npm_lock() {
    local name=$1 what=$2 status=0
    # Exits 1 for findings and for errors alike: only a report has `auditReportVersion`.
    npm audit --prefix "$work/$name" --json >"$work/$name.json" || status=$?
    if ! jq -e '.auditReportVersion' "$work/$name.json" >/dev/null; then
        echo "npm audit failed for $what (exit $status):" >&2
        cat "$work/$name.json" >&2
        exit 1
    fi
    jq --arg audit "$name" '[.vulnerabilities[].via[] | objects
        | {audit: $audit, id: (.url | split("/") | last), package: .name,
           detail: "\(.severity), \(.range): \(.title)"}]' "$work/$name.json" >"$work/$name.found.json"
}

# fetch_pinned <name> <install recipe> <archive> <commit input> <file>...
# Downloads single files at the commit an install recipe pins into the scratch folder <name>,
# instead of the whole archive (Hermes' is over 100 MB).
fetch_pinned() {
    local name=$1 recipe=$ROOT/config/runtimes/$2 archive=$3 input=$4 base file url status
    shift 4
    base=$(jq -er --arg archive "$archive" --arg input "$input" '
        .inputs[$input] as $commit | .archives[$archive].url
        | capture("^https://codeload\\.github\\.com/(?<repo>[^/]+/[^/]+)/tar\\.gz/\\{(?<pin>[A-Z_]+)\\}$")
        | select(.pin == $input and $commit != null)
        | "https://raw.githubusercontent.com/\(.repo)/\($commit)"' "$recipe") || {
        echo "$recipe: $archive is not a GitHub archive pinned by $input" >&2
        exit 1
    }
    echo "auditing $archive from $base"
    rm -rf "${work:?}/$name"
    mkdir "$work/$name"
    for file in "$@"; do
        url=$base/$file
        # --retry covers timeouts, HTTP 429 and server errors, 1, 2, 4 then 8 seconds apart or as
        # the server's Retry-After says. No --fail: over HTTP/2, macOS' curl then reports a 429 as
        # a broken transfer, which it does not retry.
        status=$(curl -sS --connect-timeout 10 --max-time 60 --retry 4 --retry-connrefused \
            --retry-max-time 90 -o "$work/$name/$file" -w '%{http_code}' "$url") || status="no answer"
        if [ "$status" != 200 ]; then
            echo "could not download $url ($status)" >&2
            exit 1
        fi
    done
}

# audit_hermes: the packages of uv.lock that the install recipe's `uv sync` installs, on every
# platform EVY is built for.
audit_hermes() {
    local recipe=$ROOT/config/runtimes/hermes/install.json dir=$work/hermes
    local uv_version python flags flag platforms platform
    local options=() locks=()
    fetch_pinned hermes hermes/install.json hermes HERMES_COMMIT uv.lock pyproject.toml
    # The uv and the Python that EVY installs Hermes with.
    uv_version=$(jq -er '.archives.uv.url | capture("/download/(?<v>[^/]+)/").v' "$toolchain")
    python=$(jq -er '.values.PYTHON_VERSION' "$toolchain")
    # `uv sync`'s choice of packages (--no-dev, --extra ...), without its --python.
    flags=$(jq -er '.steps[].run | select(. != null and .[1] == "sync")
        | .[2:index("--python")][]' "$recipe")
    while read -r flag; do options+=("$flag"); done <<<"$flags"
    python_tool uv "$uv_version" uv export --quiet --no-config --no-python-downloads \
        --project "$dir" "${options[@]}" --no-emit-project --no-header --no-annotate \
        --output-file "$dir/all.txt"
    # The export still has a marker on every package, and pip-audit silently leaves out those
    # that do not match the Python it runs on: resolve them for Hermes' Python here.
    # Intel Macs are left out: EVY is not built for them (deny.toml), and cryptography has no
    # wheel there.
    platforms=$(jq -er '.platforms | del(."macos-x86_64")[].uv' "$toolchain")
    while read -r platform; do
        python_tool uv "$uv_version" uv pip compile --quiet --no-config --no-python-downloads \
            --no-deps --no-build --generate-hashes --no-header --no-annotate \
            --python-version "$python" --python-platform "$platform" \
            --output-file "$dir/$platform.txt" "$dir/all.txt"
        locks+=("$dir/$platform.txt")
    done <<<"$platforms"
    audit_python hermes "${locks[@]}"
}

# audit_python <name> <lock>...
audit_python() {
    local name=$1 lock status=0
    local inputs=()
    shift
    echo "auditing $*"
    for lock in "$@"; do inputs+=(-r "$lock"); done
    rm -f "$work/$name.json"
    python_tool pip-audit "$PIP_AUDIT_VERSION" pip-audit \
        --disable-pip --require-hashes --strict --progress-spinner off \
        --format json --output "$work/$name.json" "${inputs[@]}" || status=$?
    # Exits 1 for findings and for errors alike: an error writes no report.
    if ! jq -e '.dependencies | length > 0' "$work/$name.json" >/dev/null; then
        echo "pip-audit failed for $* (exit $status)" >&2
        exit 1
    fi
    jq --arg audit "$name" '[.dependencies[] | . as $dep | .vulns[]
        | {audit: $audit, id, package: $dep.name,
           detail: "\($dep.version), fixed in: \(.fix_versions | join(", ") | if . == "" then "no release" else . end)"}]' \
        "$work/$name.json" >"$work/$name.found.json"
}

rm -f "$work"/*.found.json
audit_npm pi config/runtimes/pi/install.json PI_PACKAGE PI_VERSION
audit_npm browser config/runtimes/browser/install.json CHROME_SERVER_PACKAGE CHROME_SERVER_VERSION
fetch_pinned pi-acp pi/install.json pi-acp PI_ACP_COMMIT package.json package-lock.json
audit_npm_lock pi-acp pi-acp
audit_hermes
audit_python training "$ROOT/training/permissions/requirements.lock"
audit_python training-dev "$ROOT/training/permissions/requirements-dev.lock"

jq -s 'add | unique' "$work"/*.found.json >"$work/found.json"
jq -nr --slurpfile found "$work/found.json" --slurpfile known "$exceptions" '
    def key: [.audit, .id, .package];
    [$known[0][] | .audit as $audit | (.advisories // [{id, package}])[] | {audit: $audit, id, package}]
        as $exceptions
    | ($exceptions | map(key)) as $listed | ($found[0] | map(key)) as $seen
    | ($found[0][] | key as $k
        | (if $listed | index([$k]) then "excepted" else "VULNERABLE" end)
          + "  \(.audit)  \(.package)  \(.id)  \(.detail)"),
      ($exceptions[] | key as $k | select($seen | index([$k]) | not)
        | "STALE EXCEPTION  \(.audit)  \(.package)  \(.id): no longer found, remove it")
' >"$work/result.txt"
cat "$work/result.txt"
if grep -qE '^(VULNERABLE|STALE)' "$work/result.txt"; then
    echo "audit-pins: move the pin, or record why it cannot affect EVY in scripts/advisory-exceptions.json" >&2
    exit 1
fi
