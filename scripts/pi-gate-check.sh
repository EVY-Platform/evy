#!/usr/bin/env bash
# Type-check the Pi gate against the pinned Pi package and the types of the Node EVY installs
# (config/runtimes/toolchain.json), then run its tests, in a scratch folder (never in
# runtimes/pi). The tests load the gate as Pi does, as TypeScript: `node` must be one that runs
# it (EVY installs Node 24). They read the gate's rendered config, config/fixtures/gates/pi.json.
#
#   scripts/pi-gate-check.sh <scratch folder>
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[ $# -eq 1 ] || { echo "usage: $0 <scratch folder>" >&2; exit 1; }
work=$1

# shellcheck source=scripts/versions.env
. "$ROOT/scripts/versions.env"

pkg=$(jq -er '.inputs.PI_PACKAGE' "$ROOT/config/runtimes/pi/install.json")
ver=$(jq -er '.inputs.PI_VERSION' "$ROOT/config/runtimes/pi/install.json")
mkdir -p "$work"
cp "$ROOT/runtimes/pi/evy-approval.ts" "$ROOT/runtimes/pi/evy-approval.test.mjs" "$work/"
echo '{ "type": "module" }' >"$work/package.json"
npm install --prefix "$work" --no-save --ignore-scripts --no-audit --no-fund \
    "$pkg@$ver" "typescript@$TYPESCRIPT_VERSION" "@types/node@$TYPES_NODE_VERSION"
cd "$work"
node_modules/.bin/tsc --noEmit --strict --noUncheckedIndexedAccess --noImplicitReturns \
    --noImplicitOverride --noFallthroughCasesInSwitch --noUnusedLocals --noUnusedParameters \
    --erasableSyntaxOnly --verbatimModuleSyntax --target es2024 --module nodenext \
    --types node --skipLibCheck evy-approval.ts
EVY_GATE_FIXTURES="$ROOT/config/fixtures/gates" node --test evy-approval.test.mjs
