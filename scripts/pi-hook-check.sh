#!/usr/bin/env bash
# Type-check the Pi hook against the latest Pi (scripts/latest-runtimes.sh) and Node's types, then
# run its tests, in a scratch folder (never in runtimes/pi). The tests load the hook as Pi does, as
# TypeScript: `node` must be one that runs it, as the newest LTS, which EVY installs, does.
#
#   scripts/pi-hook-check.sh <scratch folder>
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[ $# -eq 1 ] || { echo "usage: $0 <scratch folder>" >&2; exit 1; }
work=$1
PI_PACKAGE=@earendil-works/pi-coding-agent

# shellcheck source=scripts/versions.env
. "$ROOT/scripts/versions.env"
# shellcheck source=scripts/latest-runtimes.sh
. "$ROOT/scripts/latest-runtimes.sh"

latest_pi
echo "type-checking against $PI_PACKAGE@$PI_VERSION"
mkdir -p "$work"
cp "$ROOT/runtimes/pi/evy-hook.ts" "$ROOT/runtimes/pi/evy-hook.test.mjs" "$work/"
echo '{ "type": "module" }' >"$work/package.json"
npm install --prefix "$work" --no-save --ignore-scripts --no-audit --no-fund \
    "$PI_PACKAGE@$PI_VERSION" "typescript@$TYPESCRIPT_VERSION" "@types/node@$TYPES_NODE_VERSION"
cd "$work"
node_modules/.bin/tsc --noEmit --strict --noUncheckedIndexedAccess --noImplicitReturns \
    --noImplicitOverride --noFallthroughCasesInSwitch --noUnusedLocals --noUnusedParameters \
    --erasableSyntaxOnly --verbatimModuleSyntax --target es2024 --module nodenext \
    --types node --skipLibCheck evy-hook.ts
EVY_HOOK_FIXTURES="$ROOT/config/fixtures/hooks" node --test evy-hook.test.mjs
