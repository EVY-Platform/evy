"""The host's own classifier and decision logic, asked through `evy-permission-ref`.

The binary is built from the host crate and found through `EVY_PERMISSION_REF`:

    cargo build --locked -p evy-host --bin evy-permission-ref
    export EVY_PERMISSION_REF="$PWD/target/debug/evy-permission-ref"

It is started on the first request and answers one JSON line per request. Without it nothing
here works: the rules exist only in the host.
"""

import atexit
import json
import math
import os
import subprocess
from typing import Any

VARIABLE = "EVY_PERMISSION_REF"
_process: subprocess.Popen[str] | None = None


def _stop():
    global _process
    process, _process = _process, None
    if process is not None:
        if process.stdin is not None:
            process.stdin.close()
        process.wait()


def _start() -> subprocess.Popen[str]:
    path = os.environ.get(VARIABLE)
    if not path:
        raise RuntimeError(
            f"{VARIABLE} is not set: build the host's reference with "
            "`cargo build --locked -p evy-host --bin evy-permission-ref` and set it to the binary"
        )
    process = subprocess.Popen(
        [path],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    atexit.register(_stop)
    return process


def ask(op: str, **fields: Any) -> Any:
    """Send one request. A request the host refuses is a `ValueError`."""
    global _process
    if _process is None:
        _process = _start()
    stdin, stdout = _process.stdin, _process.stdout
    assert stdin is not None and stdout is not None
    stdin.write(json.dumps({"op": op, **fields}, allow_nan=False) + "\n")
    stdin.flush()
    line = stdout.readline()
    if not line:
        raise RuntimeError(f"the {VARIABLE} binary stopped with status {_process.wait()}")
    reply = json.loads(line)
    if "error" in reply:
        raise ValueError(reply["error"])
    return reply["ok"]


def resolve_head(head: str, policy: dict, probabilities, evidence: str) -> dict:
    """One head resolved as the host's worker resolves it.

    `top` is the winning class and `margin` its lead; `label` is the label kept, `abstained`
    whether the head gives no answer, and `reason` why.
    """
    scores = [float(score) if math.isfinite(score) else None for score in probabilities]
    return ask("resolve_head", head=head, policy=policy, probabilities=scores, evidence=evidence)


def encode(facts: dict) -> list[str]:
    return ask("encode", facts=facts)


def evidence(facts: dict) -> str:
    return ask("evidence", facts=facts)


def decide(operation: dict, outputs, grants, requested) -> str:
    return ask(
        "decide",
        operation=operation,
        outputs=list(outputs),
        grants=sorted(grants),
        requested=sorted(requested),
    )


def asked_kinds(decision: str) -> list[str] | None:
    return ask("asked_kinds", decision=decision)
