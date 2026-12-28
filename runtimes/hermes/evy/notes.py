"""The Notes app of a Mac, as tools of Hermes.

The host writes this module on a Mac alone, beside its script (``notes.js``) and its contract
(``config/contracts/notes.json``). Each call passes EVY's hook first, as every tool of Hermes does.
Standard library only, as it runs in Hermes' own environment.
"""

import json
import subprocess
from pathlib import Path

_FOLDER = Path(__file__).resolve().parent
_NOTES = json.loads((_FOLDER / "notes.json").read_text(encoding="utf-8"))
_LIMITS, _ERRORS = _NOTES["limits"], _NOTES["errors"]
# The error of a change nobody knows the end of: Hermes calls it failed, and the hook does not.
UNSURE = _ERRORS["unsure"]


def _ask(changes, request):
    """The script's answer to `request`, as JSON text: a result, or an object with an `error`."""

    def failed(text):
        return json.dumps({"error": text}, ensure_ascii=False)

    try:
        ended = subprocess.run(
            [_NOTES["program"], *_NOTES["arguments"], str(_FOLDER / "notes.js")],
            input=request.encode(),
            capture_output=True,
            timeout=_LIMITS["wait_s"],
            check=False,
        )
    except subprocess.TimeoutExpired:
        return failed(UNSURE if changes else _ERRORS["late"])
    except OSError:
        return failed(_ERRORS["failed"])
    if ended.returncode != 0 and _NOTES["not_allowed"] in ended.stderr.decode(errors="replace"):
        return failed(_ERRORS["not_allowed"])
    # What did not say how it ended may have written the note.
    unclear = failed(UNSURE if changes else _ERRORS["failed"])
    if ended.returncode != 0 or len(ended.stdout) > _LIMITS["result_bytes"]:
        return unclear
    try:
        text = ended.stdout.decode().strip()
        answer = json.loads(text)
    except ValueError:
        return unclear
    if "error" in answer:
        return failed(_ERRORS[answer["error"]])
    return text


def _handler(name, changes):
    def handle(args, **_):
        return _ask(changes, json.dumps({"tool": name, "arguments": args, "limits": _LIMITS}))

    return handle


def register(ctx):
    for name, tool in _NOTES["tools"].items():
        ctx.register_tool(
            name=name,
            toolset=_NOTES["hermes_toolset"],
            schema={"name": name, "description": tool["description"], "parameters": tool["input_schema"]},
            handler=_handler(name, tool["changes"]),
        )
