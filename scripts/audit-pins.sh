#!/usr/bin/env bash
# Audit the npm and Python packages EVY pins outside Cargo.lock for known vulnerabilities:
#   - Pi and the browser server (config/runtimes/{pi,browser}/install.json), each resolved afresh
#     with everything it depends on, as EVY's installer resolves it;
#   - the training locks (training/permissions/requirements*.lock).
# Nothing is installed or run: npm only resolves, pip-audit only reads the locks.
#
# Not audited: pi-acp and Hermes, which EVY installs from GitHub source archives with the lock
# files inside them.
#
# A finding fails unless scripts/advisory-exceptions.json lists it, and an exception that matches
# no finding fails too, so it is removed once a pin moves past the advisory.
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

# audit_npm <name> <install recipe> <package input> <version input>
audit_npm() {
    local name=$1 recipe=$ROOT/config/runtimes/$2 pkg ver status=0
    pkg=$(jq -er --arg key "$3" '.inputs[$key]' "$recipe")
    ver=$(jq -er --arg key "$4" '.inputs[$key]' "$recipe")
    echo "auditing $pkg@$ver"
    rm -rf "${work:?}/$name"
    mkdir "$work/$name"
    echo '{ "private": true }' >"$work/$name/package.json"
    npm install --prefix "$work/$name" --package-lock-only --save-exact --ignore-scripts \
        --no-audit --no-fund "$pkg@$ver"
    # Exits 1 for findings and for errors alike: only a report has `auditReportVersion`.
    npm audit --prefix "$work/$name" --json >"$work/$name.json" || status=$?
    if ! jq -e '.auditReportVersion' "$work/$name.json" >/dev/null; then
        echo "npm audit failed for $pkg@$ver (exit $status):" >&2
        cat "$work/$name.json" >&2
        exit 1
    fi
    jq --arg audit "$name" '[.vulnerabilities[].via[] | objects
        | {audit: $audit, id: (.url | split("/") | last), package: .name,
           detail: "\(.severity), \(.range): \(.title)"}]' "$work/$name.json" >"$work/$name.found.json"
}

# audit_python <name> <lock>
audit_python() {
    local name=$1 lock=$ROOT/$2 status=0
    echo "auditing $2"
    # As in changed-lines.sh: CI's runners have pipx, and scripts/check.sh requires uv.
    if command -v uv >/dev/null; then
        runner=(uv tool run --from "pip-audit==$PIP_AUDIT_VERSION")
    else
        runner=(pipx run --spec "pip-audit==$PIP_AUDIT_VERSION")
    fi
    rm -f "$work/$name.json"
    "${runner[@]}" pip-audit --disable-pip --require-hashes --strict --progress-spinner off \
        --format json --output "$work/$name.json" -r "$lock" || status=$?
    # Exits 1 for findings and for errors alike: an error writes no report.
    if ! jq -e '.dependencies | length > 0' "$work/$name.json" >/dev/null; then
        echo "pip-audit failed for $2 (exit $status)" >&2
        exit 1
    fi
    jq --arg audit "$name" '[.dependencies[] | . as $dep | .vulns[]
        | {audit: $audit, id, package: $dep.name,
           detail: "\($dep.version), fixed in: \(.fix_versions | join(", ") | if . == "" then "no release" else . end)"}]' \
        "$work/$name.json" >"$work/$name.found.json"
}

rm -f "$work"/*.found.json
audit_npm pi pi/install.json PI_PACKAGE PI_VERSION
audit_npm browser browser/install.json CHROME_SERVER_PACKAGE CHROME_SERVER_VERSION
audit_python training training/permissions/requirements.lock
audit_python training-dev training/permissions/requirements-dev.lock

jq -s 'add | unique' "$work"/*.found.json >"$work/found.json"
jq -nr --slurpfile found "$work/found.json" --slurpfile known "$exceptions" '
    def key: [.audit, .id, .package];
    ($known[0] | map(key)) as $listed | ($found[0] | map(key)) as $seen
    | ($found[0][] | key as $k
        | (if $listed | index([$k]) then "excepted" else "VULNERABLE" end)
          + "  \(.audit)  \(.package)  \(.id)  \(.detail)"),
      ($known[0][] | key as $k | select($seen | index([$k]) | not)
        | "STALE EXCEPTION  \(.audit)  \(.package)  \(.id): no longer found, remove it")
' >"$work/result.txt"
cat "$work/result.txt"
if grep -qE '^(VULNERABLE|STALE)' "$work/result.txt"; then
    echo "audit-pins: move the pin, or record why it cannot affect EVY in scripts/advisory-exceptions.json" >&2
    exit 1
fi
