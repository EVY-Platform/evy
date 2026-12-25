#!/usr/bin/env bash
# Audit the npm and Python packages EVY uses outside Cargo.lock for known vulnerabilities:
#   - what the latest releases of the programs EVY installs bring (scripts/latest-runtimes.sh says
#     which those are, and the run prints them): Pi, by the lock file its installer installs from;
#     pi-acp and the browser server, each resolved afresh with everything it depends on, as npm
#     resolves it; Hermes, by its lock files at the release's commit;
#   - the training locks (training/permissions/requirements*.lock).
# None of the audited packages is installed or run: npm and uv only resolve, pip-audit only reads
# the locks. A lookup or a lock file that cannot be downloaded is an error, never a skipped audit.
#
# Not audited: the build backend (setuptools, wheel) Hermes' pyproject.toml asks for, which
# uv.lock does not list; and Hermes' JavaScript packages, whose pnpm lock npm cannot read.
#
# A finding fails unless scripts/advisory-exceptions.json lists it, and an exception that matches
# no finding fails too, so it is removed once a release moves past the advisory. An entry names one
# advisory (`id`, `package`), or several that share its reason (`advisories`); each is matched alone.
#
#   scripts/audit-pins.sh <scratch folder>
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[ $# -eq 1 ] || { echo "usage: $0 <scratch folder>" >&2; exit 1; }
mkdir -p "$1"
work=$(cd "$1" && pwd)
exceptions=$ROOT/scripts/advisory-exceptions.json

# shellcheck source=scripts/versions.env
. "$ROOT/scripts/versions.env"
# shellcheck source=scripts/lib/python-tool.sh
. "$ROOT/scripts/lib/python-tool.sh"
# shellcheck source=scripts/latest-runtimes.sh
. "$ROOT/scripts/latest-runtimes.sh"

# audit_npm <name> <package> <version>
audit_npm() {
    local name=$1 pkg=$2 ver=$3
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

# fetch_locks <name> <address> <file>...: downloads the files below the address into the scratch
# folder <name>.
fetch_locks() {
    local name=$1 base=$2 file
    shift 2
    echo "auditing $name from $base"
    rm -rf "${work:?}/$name"
    for file in "$@"; do
        mkdir -p "$work/$name/$(dirname "$file")"
        fetch "$base/$file" "$work/$name/$file" >/dev/null
    done
}

# export_lock <project folder> <name> [<uv export option>...]: writes <name>-<platform>.txt, the
# packages a sync with these options installs there, and adds each to `locks`.
export_lock() {
    local dir=$1 name=$2 python platform
    shift 2
    python=$(cat "$work/hermes/.python-version")
    python_tool uv "$UV_VERSION" uv export --quiet --no-config --no-python-downloads \
        --project "$dir" --no-dev "$@" --no-emit-project --no-header --no-annotate \
        --output-file "$dir/$name.txt"
    # The export still has a marker on every package, and pip-audit silently leaves out those
    # that do not match the Python it runs on: resolve them for Hermes' Python here.
    # The platforms are those EVY is built for (deny.toml).
    for platform in aarch64-apple-darwin x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
        python_tool uv "$UV_VERSION" uv pip compile --quiet --no-config --no-python-downloads \
            --no-deps --no-build --generate-hashes --no-header --no-annotate \
            --python-version "$python" --python-platform "$platform" \
            --output-file "$dir/$name-$platform.txt" "$dir/$name.txt"
        locks+=("$dir/$name-$platform.txt")
    done
}

# audit_hermes: the packages its installer's `pm install` brings: those of its extra `all`, and those
# its package manager runs on.
audit_hermes() {
    local locks=()
    fetch_locks hermes "https://raw.githubusercontent.com/$HERMES_REPOSITORY/$HERMES_COMMIT" \
        .python-version pyproject.toml uv.lock pm/pyproject.toml pm/uv.lock
    export_lock "$work/hermes" app --extra all
    export_lock "$work/hermes/pm" pm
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
latest_pi
latest_pi_acp
latest_hermes
latest_chrome_server
echo "Pi $PI_VERSION, pi-acp $PI_ACP_VERSION, Hermes $HERMES_TAG, chrome-devtools-mcp $CHROME_SERVER_VERSION"
fetch_locks pi "$PI_RELEASES/$PI_VERSION" package.json package-lock.json
audit_npm_lock pi "Pi $PI_VERSION"
audit_npm pi-acp "$(npm_package pi-acp)" "$PI_ACP_VERSION"
audit_npm browser "$(npm_package chrome-devtools-mcp)" "$CHROME_SERVER_VERSION"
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
    echo "audit-pins: record why each cannot affect EVY in scripts/advisory-exceptions.json, or remove a stale exception" >&2
    exit 1
fi
