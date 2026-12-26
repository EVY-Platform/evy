"""Every case in ``config/fixtures/hooks/wire.json`` against the real Hermes hook in ``evy/``.

The plugin is imported as Hermes imports it, registered through a stand-in for Hermes' plugin
context, and called as Hermes calls its hooks, against a stub of EVY's permission route. Needs no
Hermes: ``EVY_HOOK_FIXTURES=config/fixtures/hooks python -m unittest evy_hook_test`` in this folder.
"""

import contextlib
import copy
import importlib.util
import io
import json
import os
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

WIRE = json.loads((Path(os.environ["EVY_HOOK_FIXTURES"]) / "wire.json").read_text())
PLUGIN = Path(__file__).resolve().parent / "evy"
KNOWN = {
    "wire": {"about", "path", "environment", "token", "headers", "structured_content", "cases"},
    "case": {"name", "unset", "load", "steps"},
    "step": {"event", "request", "answer", "expect", "stderr"},
}
IDS = {"task_id": "", "turn_id": "", "api_request_id": "", "conversation_id": "", "middleware_trace": []}


class Route:
    """The route's stub: answers each request with ``answer`` and records what it was sent."""

    def __init__(self):
        self.answer = None
        self.seen = []
        route = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["content-length"])))
                route.seen.append({"method": self.command, "path": self.path, "headers": self.headers, "body": body})
                answer = route.answer
                if answer == "unreachable":
                    self.close_connection = True
                    return
                # A request the step does not expect gets an answer at once, so the step fails
                # instead of waiting on a hook that sets no timeout.
                answer = answer or {"status": 500, "body": {}}
                data = answer["text"].encode() if "text" in answer else json.dumps(answer["body"]).encode()
                self.send_response(answer["status"])
                self.send_header("content-type", "text/html" if "text" in answer else "application/json")
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()


class Context:
    """Hermes' plugin context, as far as the hook may use it."""

    def __init__(self):
        self.hooks = {}

    def register_hook(self, name, callback):
        assert name not in self.hooks, f"{name} registered twice"
        self.hooks[name] = callback


def load(unset):
    """Imports the plugin as Hermes' loader does, under the launch environment, and registers it."""
    os.environ[WIRE["environment"]["url"]] = URL
    os.environ[WIRE["environment"]["token"]] = WIRE["token"]
    for name in unset:
        del os.environ[name]
    spec = importlib.util.spec_from_file_location(
        "hermes_plugins.evy", PLUGIN / "__init__.py", submodule_search_locations=[str(PLUGIN)]
    )
    module = importlib.util.module_from_spec(spec)
    try:
        spec.loader.exec_module(module)
    finally:
        for name in WIRE["environment"].values():
            assert name not in os.environ, f"{name} is still in the environment"
    ctx = Context()
    module.register(ctx)
    assert sorted(ctx.hooks) == ["on_session_open", "post_tool_call", "pre_tool_call"], ctx.hooks
    return ctx.hooks


def obeyed(arguments, returned):
    """What Hermes does with a pre_tool_call return: nothing lets the call run, a block needs a message."""
    if returned is None:
        return "pass", arguments
    assert set(returned) == {"action", "message"} and returned["action"] == "block", returned
    assert returned["message"], returned
    return "block", returned["message"]


ROUTE = Route()
URL = f"http://127.0.0.1:{ROUTE.server.server_port}{WIRE['path']}"


class WireCases(unittest.TestCase):
    def setUp(self):
        self.environment = dict(os.environ)
        self.addCleanup(lambda: (os.environ.clear(), os.environ.update(self.environment)))

    def step(self, hooks, step):
        self.assertLessEqual(set(step), KNOWN["step"])
        event = step["event"]
        ROUTE.answer, ROUTE.seen = step.get("answer"), []
        arguments = copy.deepcopy(event.get("arguments"))
        with contextlib.redirect_stderr(io.StringIO()) as stderr:
            if event["kind"] == "session_start":
                returned = hooks["on_session_open"](
                    session_id=event["session_id"], platform="acp", reason="create", telemetry_schema_version="1"
                )
            elif event["kind"] == "tool_call":
                returned = hooks["pre_tool_call"](
                    tool_name=event["tool"],
                    args=arguments,
                    session_id=event["session_id"],
                    tool_call_id=event["tool_call_id"],
                    **IDS,
                )
            elif event["kind"] == "tool_result":
                returned = hooks["post_tool_call"](
                    tool_name=event["tool"],
                    args={},
                    result=event["text"],
                    session_id=event["session_id"],
                    tool_call_id=event["tool_call_id"],
                    duration_ms=1,
                    status=event["status"],
                    error_type=None,
                    error_message=None,
                    **IDS,
                )
            else:
                self.fail(f"unhandled event {event['kind']}")

        if step["request"] is None:
            self.assertEqual(ROUTE.seen, [])
        else:
            self.assertEqual(len(ROUTE.seen), 1)
            sent = ROUTE.seen[0]
            self.assertEqual((sent["method"], sent["path"]), ("POST", WIRE["path"]))
            for name, expected in WIRE["headers"].items():
                self.assertEqual(sent["headers"][name], expected)
            self.assertEqual(sent["body"], step["request"])
        self.assertEqual(stderr.getvalue() != "", bool(step.get("stderr")), stderr.getvalue())
        self.assertNotIn(WIRE["token"], stderr.getvalue())

        if event["kind"] != "tool_call":
            self.assertNotIn("expect", step)
            self.assertIsNone(returned)
            return
        self.assertEqual(arguments, event["arguments"], "the hook changed the arguments in place")
        outcome, detail = obeyed(arguments, returned)
        self.assertEqual(outcome, step["expect"]["outcome"])
        self.assertEqual(detail, step["expect"]["arguments" if outcome == "pass" else "message"])


class HermesOutcomes(unittest.TestCase):
    """Outcomes only Hermes has, so the wire cases shared with Pi do not carry them."""

    def setUp(self):
        environment = dict(os.environ)
        self.addCleanup(lambda: (os.environ.clear(), os.environ.update(environment)))
        self.hooks = load([])
        ROUTE.answer = {"status": 200, "body": {"decision": "allow", "operation": "op-a", "result": 0}}
        self.assertIsNone(
            self.hooks["pre_tool_call"](tool_name="read", args={}, session_id="ses-1", tool_call_id="call-1", **IDS)
        )
        ROUTE.answer = {"status": 200, "body": {}}

    def result(self, status, error_type):
        """What the hook sends for a result of the allowed call's id."""
        ROUTE.seen = []
        self.hooks["post_tool_call"](
            tool_name="read",
            args={},
            result="",
            session_id="ses-1",
            tool_call_id="call-1",
            duration_ms=1,
            status=status,
            error_type=error_type,
            error_message=None,
            **IDS,
        )
        return [sent["body"] for sent in ROUTE.seen]

    def test_a_call_that_timed_out_is_reported_as_unknown(self):
        unknown = {"verb": "report", "operation": "op-a", "outcome": "unknown"}
        self.assertEqual(self.result("timeout", "tool_timeout"), [unknown])

    def test_a_call_that_returned_an_error_is_reported_as_failed(self):
        failed = {"verb": "report", "operation": "op-a", "outcome": "failed"}
        self.assertEqual(self.result("error", "tool_error"), [failed])

    def test_unreadable_arguments_leave_the_running_calls_operation_in_place(self):
        self.assertEqual(self.result("error", "invalid_tool_arguments"), [])
        completed = {"verb": "report", "operation": "op-a", "outcome": "completed"}
        self.assertEqual(self.result("ok", None), [completed])


def case_test(case):
    def test(self):
        self.assertLessEqual(set(case), KNOWN["case"])
        if case.get("load") == "fails":
            names = WIRE["environment"]
            with self.assertRaisesRegex(RuntimeError, f" {names['url']} and {names['token']}$"):
                load(case.get("unset") or [])
            self.assertEqual(case["steps"], [])
            return
        self.assertNotIn("load", case)
        hooks = load(case.get("unset") or [])
        for step in case["steps"]:
            self.step(hooks, step)

    return test


assert set(WIRE) == KNOWN["wire"], set(WIRE) ^ KNOWN["wire"]
for number, case in enumerate(WIRE["cases"]):
    setattr(WireCases, f"test_{number:02}_{case['name'].replace(' ', '_')}", case_test(case))
