"""Import a host-held conversation into the Hermes profile through the gateway's own
``session.mutate`` / ``import`` verb (the gateway is the only state.db writer).

Run INSIDE the slim container (default user ``hermes``), script on stdin, input in a file:
  docker exec -i -e HERMES_HOME=/data/profiles/evy -e PYTHONPATH=/opt/hermes \
    -e IMPORT_FILE=/data/evy-import/<session_id>.json \
    <container> /opt/hermes/.venv/bin/python - < import_session.py

Input (JSON file named by env IMPORT_FILE; a file, not an env var, because long chats exceed
the per-argument size limit):
  {"session_id": str, "cwd": str, "source": str (optional, default "acp"),
   "turns": [{"role": "user"|"assistant", "content": str, "message_uid": str, "timestamp": float}, ...]}

The host always chooses a fresh ``session_id``: re-importing an existing ID fails with
``revision_conflict``. No rename/title call is made: titles stay in EVY (a repeated title fails
in Hermes).

Prints {"session_id": ..., "receipt": ...} on stdout and exits 0 only when the session was
imported (not skipped).
"""
import json
import os
import sys
import uuid

import hermes_bootstrap  # noqa: F401  (PM dependency activation, as every Hermes entry point does)

from hermes_cli.gateway_session_store import session_store

with open(os.environ["IMPORT_FILE"], encoding="utf-8") as f:
    spec = json.load(f)
session_id = spec["session_id"]
row = {
    "id": session_id,
    "source": spec.get("source", "acp"),
    "cwd": spec.get("cwd"),
    "messages": spec["turns"],
}
try:
    receipt = session_store().call("session.mutate", session_id=session_id, request_id=uuid.uuid4().hex,
                                   expected_revision=0, operation="import", payload={"sessions": [row]})
except Exception as exc:  # e.g. GatewayRPCError: revision_conflict (the id already exists)
    sys.exit(f"Hermes refused the import of {session_id}: {type(exc).__name__}: {exc}")
print(json.dumps({"session_id": session_id, "receipt": receipt}, default=str))
# receipt: {"ok": true, "revision": 1, "imported": 1, "imported_ids": [...], "skipped_ids": [...], ...}
if not isinstance(receipt, dict) or session_id not in (receipt.get("imported_ids") or []):
    sys.exit(f"Hermes did not import {session_id}: {json.dumps(receipt, default=str)}")
