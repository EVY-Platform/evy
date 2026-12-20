#!/usr/bin/env bash
# Type-check the training scripts and run their tests with the Python environment given
# (training/permissions/requirements.lock and requirements-dev.lock installed in it).
# No tests found and a skipped test both fail. Then the cases the Hermes gate shares with the Pi
# gate (config/fixtures/gates/cases.json), which need no Hermes.
#
#   scripts/python-tests.sh <environment folder>
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[ $# -eq 1 ] || { echo "usage: $0 <environment folder>" >&2; exit 1; }
env_dir=$(cd "$1" && pwd)

cd "$ROOT"
"$env_dir/bin/ty" check training/permissions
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
