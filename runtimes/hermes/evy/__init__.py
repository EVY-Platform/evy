"""EVY's hook for Hermes (the protocol, by example: ``config/fixtures/hooks/wire.json``).

Hermes runs the tools itself, on the arguments the model wrote. The hook knows no tool names, paths
or rules: EVY decides. The hooks fire in the gateway; each ``hermes acp`` process imports the plugin
too, unused. On a Mac the plugin has the tools of the Notes app too (``notes.py``).
Standard library only, as it runs in Hermes' own environment.
"""

import json
import os
import sys
import urllib.error
import urllib.request

# Model-facing: the text of `unavailable` in config/contracts/preflight.json, which owns it.
FAILED = "EVY could not check this step, so it did not run."

# Before anything else: no command Hermes starts may inherit them.
_URL = os.environ.pop("EVY_HOOK_URL", None)
_TOKEN = os.environ.pop("EVY_HOOK_TOKEN", None)
if not _URL or not _TOKEN:
    raise RuntimeError("EVY's hook needs EVY_HOOK_URL and EVY_HOOK_TOKEN")

if sys.platform == "darwin":
    from . import notes
else:
    notes = None

# No proxy from the environment: the token goes to EVY and nowhere else.
_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
# By session and tool call id, from an allowed check to its result: the operation and how many
# bytes of the result EVY wants. EVY refuses an empty id, and an id whose call it still waits for.
_allowed: dict[tuple[str, str], tuple[str, int]] = {}


def _send(body):
    request = urllib.request.Request(
        _URL,
        data=json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {_TOKEN}", "Content-Type": "application/json"},
        method="POST",
    )
    try:
        with _OPENER.open(request) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        with error:
            return error.code, error.read()


def _tell(body):
    """EVY notices a missing attach or report itself, so a failure only leaves a line in the log."""
    try:
        status, _ = _send(body)
        if status != 200:
            print(f"EVY hook: {body['verb']} answered {status}", file=sys.stderr)
    except Exception as error:
        print(f"EVY hook: {body['verb']} failed: {error!r}", file=sys.stderr)


def _ruling(status, raw):
    """The host's answer to a check, or None when it is not one."""
    if status != 200:
        return None
    try:
        answer = json.loads(raw)
    except ValueError:
        return None
    if not isinstance(answer, dict):
        return None
    reason, operation, wanted = answer.get("reason"), answer.get("operation"), answer.get("result")
    if answer.get("decision") == "deny" and isinstance(reason, str) and reason:
        return answer
    if (
        answer.get("decision") == "allow"
        and isinstance(operation, str)
        and operation
        and type(wanted) is int
        and wanted >= 0
        and "arguments" not in answer
    ):
        return answer
    return None


def on_session_open(session_id, **_):
    _tell({"verb": "attach", "session_id": session_id})


def pre_tool_call(tool_name, args, session_id, tool_call_id, **_):
    try:
        answer = _ruling(
            *_send(
                {
                    "verb": "check",
                    "session_id": session_id,
                    "tool_call_id": tool_call_id,
                    "tool": tool_name,
                    "arguments": args,
                }
            )
        )
    except Exception:
        answer = None
    # Hermes runs a call whose block has no message, so every block carries one.
    if answer is None:
        return {"action": "block", "message": FAILED}
    if answer["decision"] == "deny":
        return {"action": "block", "message": answer["reason"]}
    _allowed[(session_id, tool_call_id)] = (answer["operation"], answer["result"])
    return None


def post_tool_call(session_id, tool_call_id, status, result, error_type, error_message, **_):
    # Hermes calls this for calls that never ran too (blocked, cancelled, arguments it could not
    # read). Such a call may repeat the id of one still running, so only a call that ran takes the
    # operation. One Hermes gave up waiting for did run, and may still be running: nobody knows
    # how it ended.
    outcome = {"ok": "completed", "error": "failed", "timeout": "unknown"}.get(status)
    if error_type == "invalid_tool_arguments":
        outcome = None
    elif outcome == "failed" and notes and error_message == notes.UNSURE:
        outcome = "unknown"
    allowed = _allowed.pop((session_id, tool_call_id), None) if outcome else None
    if allowed is None:
        return
    operation, wanted = allowed
    body = {"verb": "report", "operation": operation, "outcome": outcome}
    if wanted:
        text = str(result)
        # A character is at least one byte, so the first `wanted` characters hold the first
        # `wanted` bytes.
        data = text[:wanted].encode()
        body["result"] = data[:wanted].decode(errors="ignore")
        if len(text) > wanted or len(data) > wanted:
            body["truncated"] = True
    _tell(body)


def register(ctx):
    ctx.register_hook("on_session_open", on_session_open)
    ctx.register_hook("pre_tool_call", pre_tool_call)
    ctx.register_hook("post_tool_call", post_tool_call)
    if notes:
        notes.register(ctx)
