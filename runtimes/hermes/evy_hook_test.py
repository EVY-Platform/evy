"""Every case in ``config/fixtures/hooks/wire.json`` against the real Hermes hook in ``evy/``, and its
tools of the Notes app against a scripted ``osascript``.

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
import shutil
import sys
import tempfile
import threading
import types
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

WIRE = json.loads((Path(os.environ["EVY_HOOK_FIXTURES"]) / "wire.json").read_text())
SOURCE = Path(__file__).resolve().parent / "evy"
NOTES = json.loads((SOURCE.parents[2] / "config/contracts/notes.json").read_text())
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
        self.tools = {}

    def register_hook(self, name, callback):
        assert name not in self.hooks, f"{name} registered twice"
        self.hooks[name] = callback

    def register_tool(self, name, toolset, schema, handler):
        assert name not in self.tools, f"{name} registered twice"
        self.tools[name] = {"toolset": toolset, "schema": schema, "handler": handler}


def load(unset, folder=SOURCE, platform="linux"):
    """Imports the plugin in ``folder`` as Hermes' loader does, under the launch environment and on
    ``platform``, and registers it."""
    os.environ[WIRE["environment"]["url"]] = URL
    os.environ[WIRE["environment"]["token"]] = WIRE["token"]
    for name in unset:
        del os.environ[name]
    spec = importlib.util.spec_from_file_location(
        "hermes_plugins.evy", folder / "__init__.py", submodule_search_locations=[str(folder)]
    )
    module = importlib.util.module_from_spec(spec)
    parent = types.ModuleType("hermes_plugins")
    parent.__path__ = []
    modules = {parent.__name__: parent, spec.name: module}
    # Under the machine's own platform: on Linux it cannot be imported as if on a Mac.
    importlib.import_module("urllib.request")
    try:
        with mock.patch.dict(sys.modules, modules), mock.patch.object(sys, "platform", platform):
            spec.loader.exec_module(module)
    finally:
        for name in WIRE["environment"].values():
            assert name not in os.environ, f"{name} is still in the environment"
    ctx = Context()
    module.register(ctx)
    assert sorted(ctx.hooks) == ["on_session_open", "post_tool_call", "pre_tool_call"], ctx.hooks
    return ctx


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
        self.hooks = load([]).hooks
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


class NotesTools(unittest.TestCase):
    """The tools of the Notes app, in a folder with the files the host writes there on a Mac."""

    def setUp(self):
        environment = dict(os.environ)
        self.addCleanup(lambda: (os.environ.clear(), os.environ.update(environment)))
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        for source in SOURCE.glob("*.*"):
            shutil.copy(source, self.folder)

    def osascript(self, script, **limits):
        """The plugin with an ``osascript`` that runs ``script`` (of ``sh``)."""
        program = self.folder / "osascript"
        program.write_text(f"#!/bin/sh\ncd '{self.folder}'\n{script}\n")
        program.chmod(0o755)
        contract = {**NOTES, "program": str(program), "limits": {**NOTES["limits"], **limits}}
        (self.folder / "notes.json").write_text(json.dumps(contract))
        return load([], self.folder, "darwin")

    def ends(self, script, tool="notes_append", **limits):
        """What the model is told of a call that ``osascript`` answered so, and the outcome EVY is told."""
        plugin = self.osascript(script, **limits)
        call = {"tool_name": tool, "args": {"id": "n1", "text": "x"}, "session_id": "ses-1", "tool_call_id": "call-1"}
        ROUTE.answer = {"status": 200, "body": {"decision": "allow", "operation": "op-a", "result": 0}}
        self.assertIsNone(plugin.hooks["pre_tool_call"](**call, **IDS))
        result = plugin.tools[tool]["handler"](call["args"], task_id="t1")
        # As Hermes reads the result of a tool (tools/calls.py, _tool_result_observer_fields).
        error = json.loads(result).get("error")
        ended = ("error", "tool_error", error) if error else ("ok", None, None)
        ROUTE.answer, ROUTE.seen = {"status": 200, "body": {}}, []
        plugin.hooks["post_tool_call"](
            **call, result=result, duration_ms=1, **dict(zip(("status", "error_type", "error_message"), ended)), **IDS
        )
        [sent] = ROUTE.seen
        return error or json.loads(result), sent["body"]["outcome"]

    def test_the_tools_are_those_of_the_contract_and_only_a_mac_has_them(self):
        tools = self.osascript("").tools
        self.assertEqual(list(tools), list(NOTES["tools"]))
        for name, tool in NOTES["tools"].items():
            schema = {"name": name, "description": tool["description"], "parameters": tool["input_schema"]}
            self.assertEqual((tools[name]["toolset"], tools[name]["schema"]), (NOTES["hermes_toolset"], schema))
        self.assertEqual(load([]).tools, {})

    def test_the_script_gets_the_request_on_its_input_and_its_answer_is_the_result(self):
        answer = {"changed": {"id": "n1", "title": "Été"}}
        script = f"""printf '%s\\n' "$@" > given; cat > request; echo '{json.dumps(answer, ensure_ascii=False)}'"""
        self.assertEqual(self.ends(script), (answer, "completed"))
        given = (self.folder / "given").read_text().splitlines()
        self.assertEqual(given, [*NOTES["arguments"], str(self.folder.resolve() / "notes.js")])
        request = json.loads((self.folder / "request").read_text())
        arguments = {"id": "n1", "text": "x"}
        self.assertEqual(request, {"tool": "notes_append", "arguments": arguments, "limits": NOTES["limits"]})

    def test_an_error_of_the_script_is_told_in_words_and_failed(self):
        for word in ("arguments", "no_note", "locked", "attachments", "shared", "failed"):
            with self.subTest(word):
                self.assertEqual(self.ends(f"""echo '{{"error":"{word}"}}'"""), (NOTES["errors"][word], "failed"))

    def test_a_mac_that_does_not_allow_it_says_where_the_owner_can(self):
        script = f"echo 'execution error: Not authorized ({NOTES['not_allowed']})' >&2; exit 1"
        self.assertEqual(self.ends(script), (NOTES["errors"]["not_allowed"], "failed"))

    def test_a_change_that_did_not_say_how_it_ended_may_have_happened(self):
        unclear = {
            "slow": "exec sleep 30",
            "broke": "exit 1",
            "odd": "echo oops",
            "long": """printf '{"id":"%0200d"}' 1""",
        }
        for name, script in unclear.items():
            limits = {"wait_s": 0.5} if name == "slow" else {"result_bytes": 100}
            with self.subTest(name):
                self.assertEqual(self.ends(script, **limits), (NOTES["errors"]["unsure"], "unknown"))
                error = NOTES["errors"]["late" if name == "slow" else "failed"]
                self.assertEqual(self.ends(script, "notes_read", **limits), (error, "failed"))

    def test_a_script_that_never_started_changed_nothing(self):
        plugin = self.osascript("")
        (self.folder / "osascript").unlink()
        result = plugin.tools["notes_create"]["handler"]({"title": "a", "text": "b"})
        self.assertEqual(json.loads(result), {"error": NOTES["errors"]["failed"]})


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
        hooks = load(case.get("unset") or []).hooks
        for step in case["steps"]:
            self.step(hooks, step)

    return test


assert set(WIRE) == KNOWN["wire"], set(WIRE) ^ KNOWN["wire"]
for number, case in enumerate(WIRE["cases"]):
    setattr(WireCases, f"test_{number:02}_{case['name'].replace(' ', '_')}", case_test(case))
