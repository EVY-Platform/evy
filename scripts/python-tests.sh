#!/usr/bin/env bash
# Type-check the training scripts and run their tests with the Python environment given
# (training/permissions/requirements.lock and requirements-dev.lock installed in it).
# The scripts ask the host for its classifier and decision logic, so the host's reference
# binary is built first and named in EVY_PERMISSION_REF.
# No tests found and a skipped test both fail. Then the cases the Hermes gate
# (runtimes/hermes/evy_policy.py, tested by runtimes/hermes/evy_policy_test.py against its
# rendered config config/fixtures/gates/hermes.json) shares with the Pi gate
# (config/fixtures/gates/cases.json), which need no Hermes. Then the Hermes hook's suite
# (runtimes/hermes/evy_hook_test.py) against the cases it shares with the Pi hook.
#
#   scripts/python-tests.sh <environment folder>
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[ $# -eq 1 ] || { echo "usage: $0 <environment folder>" >&2; exit 1; }
env_dir=$(cd "$1" && pwd)

cd "$ROOT"
cargo build --locked -p evy-host --bin evy-permission-ref
target_dir=$(cargo metadata --locked --format-version 1 --no-deps | jq -er '.target_directory')
export EVY_PERMISSION_REF="$target_dir/debug/evy-permission-ref"
"$env_dir/bin/ty" check --python "$env_dir" training/permissions
"$env_dir/bin/python" - <<'PY'
import unittest

suite = unittest.defaultTestLoader.discover("training/permissions/tests")
result = unittest.TextTestRunner(verbosity=2).run(suite)
if not result.wasSuccessful() or result.testsRun == 0 or result.skipped:
    raise SystemExit(1)
PY
cd runtimes/hermes
EVY_GATE_FIXTURES="$ROOT/config/fixtures/gates" "$env_dir/bin/python" -B -m unittest -v \
    evy_policy_test.SharedCases
EVY_HOOK_FIXTURES="$ROOT/config/fixtures/hooks" "$env_dir/bin/python" -B -W error -m unittest -v \
    evy_hook_test
