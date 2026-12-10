"""Import a host-held conversation into the Hermes profile through the gateway's own
``session.mutate`` / ``import`` verb (the gateway is the only state.db writer).

Run INSIDE the slim container (default user ``hermes``), script on stdin, input in a file:
  docker exec -i -e HERMES_HOME=/data/profiles/evy -e PYTHONPATH=/opt/hermes \
    -e IMPORT_FILE=/data/evy-import/<session_id>.json \
    <container> /opt/hermes/.venv/bin/python - < import_session.py

Input (JSON file named by env IMPORT_FILE; a file, not an env var, because long chats exceed
the per-argument size limit):
  {"session_id": str, "cwd": str,
   "turns": [{"role": "user"|"assistant", "content": str, "message_uid": str, "timestamp": float}, ...]}

The host always chooses a fresh ``session_id``: re-importing an existing ID fails with
``revision_conflict``. No rename/title call is made: titles stay in EVY (a repeated title fails
in Hermes).

Prints {"session_id": ..., "receipt": ...} on stdout.
"""
import json
import os
import uuid

import hermes_bootstrap  # noqa: F401  (PM dependency activation, as every Hermes entry point does)

from hermes_cli.gateway_session_store import session_store
from session_rules.session_ids import new_session_id

with open(os.environ["IMPORT_FILE"], encoding="utf-8") as f:
    spec = json.load(f)
session_id = spec.get("session_id") or new_session_id()
row = {
    "id": session_id,
    "source": spec.get("source", "acp"),
    "cwd": spec.get("cwd"),
    "messages": spec["turns"],
}
store = session_store()
receipt = store.call("session.mutate", session_id=session_id, request_id=uuid.uuid4().hex, expected_revision=0,
                     operation="import", payload={"sessions": [row]})
print(json.dumps({"session_id": session_id, "receipt": receipt}, default=str))
