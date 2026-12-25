"""Import a host-held conversation into the Hermes profile through the gateway's own import
verb (the gateway is the only state.db writer).

Run with Hermes' own Python, script on stdin, input file as the argument. `hermes
--print-runtime-command` names that Python first, and `hermes --version` the source folder:
  HERMES_HOME=<hermes-data>/profiles/evy PYTHONPATH=<source folder> \
    <python> - <hermes-data>/evy-import/<session_id>.json < import_session.py

Input (a JSON file, not an argument value, because long chats exceed the per-argument size
limit). Every fixed value comes from the host (config/contracts/hermes-session.json):
  {"session_id": str, "cwd": str, "source": str,
   "turns": [{"role": str, "content": str, "message_uid": str, "timestamp": float}, ...],
   "import": {"method": str, "operation": str, "expected_revision": int, "imported_ids": str}}

The host always chooses a fresh ``session_id``: re-importing an existing ID fails with
``revision_conflict``. No rename/title call is made: titles stay in EVY (a repeated title fails
in Hermes).

Prints {"session_id": ..., "receipt": ...} on stdout and exits 0 only when the session was
imported (not skipped).
"""

import json
import sys
import uuid

import hermes_bootstrap  # noqa: F401  (PM dependency activation, as every Hermes entry point does)
from hermes_cli.gateway_session_store import session_store

with open(sys.argv[1], "rb") as f:
    spec = json.load(f)
session_id = spec["session_id"]
call = spec["import"]
row = {
    "id": session_id,
    "source": spec["source"],
    "cwd": spec.get("cwd"),
    "messages": spec["turns"],
}
try:
    receipt = session_store().call(
        call["method"],
        session_id=session_id,
        request_id=uuid.uuid4().hex,
        expected_revision=call["expected_revision"],
        operation=call["operation"],
        payload={"sessions": [row]},
    )
except Exception as exc:  # e.g. GatewayRPCError: revision_conflict (the id already exists)
    sys.exit(f"Hermes refused the import of {session_id}: {type(exc).__name__}: {exc}")
print(json.dumps({"session_id": session_id, "receipt": receipt}, default=str))
# receipt: {"ok": true, "revision": 1, "imported": 1, "imported_ids": [...], "skipped_ids": [...], ...}
if not isinstance(receipt, dict) or session_id not in (receipt.get(call["imported_ids"]) or []):
    sys.exit(f"Hermes did not import {session_id}: {json.dumps(receipt, default=str)}")
