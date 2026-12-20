"""Checks of EVY's Hermes gate against Hermes' own modules and a stand-in for EVY.

Run with the installed Hermes' Python beside a copy of ``evy_policy.py``, with ``HERMES_HOME`` and
``HOME`` in a temporary folder and ``EVY_GATE_FIXTURES`` naming ``config/fixtures/gates``
(live_approvals' ``hermes_gate_runs_only_the_command_evy_checked`` does this):
``python -m unittest evy_policy_test``. ``SharedCases`` needs no Hermes: ``scripts/python-tests.sh``
runs it on its own.
"""

import json
import os
import shutil
import stat
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest.mock import patch

import evy_policy

MESSAGES = {
    name: name
    for name in (
        "denied",
        "unavailable",
        "outside",
        "changed",
        "different",
        "not_enabled",
        "permissive_editor",
        "write_unverified",
    )
}
# The gate file's launch-independent part as the host renders it, and the cases both gates answer.
FIXTURES = Path(os.environ["EVY_GATE_FIXTURES"])
RENDERED = json.loads((FIXTURES / "hermes.json").read_text())
SHARED = json.loads((FIXTURES / "cases.json").read_text())
EVY_TOOLS = "mcp_evy_"
BROWSER = "mcp__chrome_devtools__"
FIRST_STEP = "first step"


class Route:
    """A stand-in for EVY's permission route: lets everything through, records each request and
    can run ``during_prepare`` while it answers ``prepare``."""

    def __init__(self):
        self.seen = []
        self.during_prepare = None
        route = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["content-length"])))
                route.seen.append(body)
                if body["verb"] == "prepare":
                    if route.during_prepare:
                        route.during_prepare()
                    answer = {"decision": "proceed", "operation": "op", "permit": "permit"}
                elif body["verb"] == "claim":
                    answer = {"ok": True}
                else:
                    answer = {}
                data = json.dumps(answer).encode()
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def verbs(self):
        return [body["verb"] for body in self.seen]


class CommandGate(unittest.TestCase):
    @staticmethod
    def base_config(route, workspace, policy):
        """The gate file's protocol and texts, for ``workspace``, asking ``route``."""
        return {
            "url": f"http://127.0.0.1:{route.server.server_port}/",
            "authorization": "Bearer test",
            "protocol": RENDERED["protocol"],
            "timeouts_ms": {"prepare": 5000, "call": 5000},
            "workspace": workspace,
            "policy_dir": policy,
            "commands": {"set": {}, "unset": [], "unset_prefixes": []},
            "command_tools": [],
            "gate": {**RENDERED["gate"], "messages": MESSAGES},
            "refused_arguments": {},
            "mcp_server": "evy",
            "program": "hermes",
        }

    @classmethod
    def setUpClass(cls):
        cls.root = tempfile.mkdtemp(prefix="evy-hermes-gate-")
        cls.workspace = os.path.join(cls.root, "workspace")
        cls.home = os.path.join(cls.root, "owner")
        policy = os.path.join(cls.root, "policy")
        for folder in (cls.workspace, cls.home, policy):
            os.mkdir(folder)
        cls.route = Route()
        mark_file = os.path.join(cls.root, "commands.mark")
        with open(mark_file, "w") as f:
            f.write("launch")
        cls.mark = {"variable": "EVY_COMMAND_MARK", "value": "launch", "prefix": f"exec 9<'{mark_file}' || exit 126\n"}
        cls.config = {
            **cls.base_config(cls.route, cls.workspace, policy),
            "tools": ["terminal"],
            "commands": {
                "set": {"HOME": cls.home, "PATH": os.environ["PATH"]},
                "unset": ["EVY_GATE_CONFIG"],
                "unset_prefixes": ["HERMES_"],
                "mark": cls.mark,
            },
            "command_tools": ["terminal"],
            "changes": [],
            "path_defaults": {},
            "browser": {
                "server": {
                    "name": "chrome-devtools",
                    "tools_prefix": BROWSER,
                    "command": "node",
                    "args": [],
                    "env": {},
                    "first_step": FIRST_STEP,
                    "unreachable": ["Could not connect"],
                },
                "tools": [BROWSER + "list_pages", BROWSER + "evaluate_script"],
                "reply_tools": [BROWSER + "list_pages"],
                "reply_chars": 16,
            },
        }
        with open(os.path.join(policy, "gate.json"), "w") as f:
            json.dump(cls.config, f)
        os.chmod(policy, stat.S_IRUSR | stat.S_IXUSR)
        os.environ["EVY_GATE_CONFIG"] = os.path.join(policy, "gate.json")
        cls.config = evy_policy.load_config()

        import hermes_bootstrap  # noqa: F401  (as the launcher does)
        from acp_adapter import edit_approval
        from agent import display
        from approval import gate as approvals
        from tools.registry import ToolRegistry

        cls.addClassCleanup(setattr, display, "_snapshot_text", display._snapshot_text)
        cls.addClassCleanup(setattr, edit_approval, "_read_text_if_exists", edit_approval._read_text_if_exists)

        cls.approvals = approvals
        cls.ran = []
        cls.answers = []

        def handler(_registry, name, args, **_):
            if name.startswith(BROWSER):
                # What Hermes returns for an MCP tool: the server's text, or its error.
                cls.ran.append((name, dict(args)))
                return json.dumps(cls.browser_result)
            # What Hermes' handler would do: its own question about the command, then the effect.
            cls.answers.append(
                approvals._ask_human(
                    approvals._COMMAND_GATE,
                    command=args["command"],
                    description="flagged",
                    pattern_key="flagged",
                    pattern_keys=["flagged"],
                    session_key="evy-test",
                    approval_callback=None,
                    is_cli=False,
                    is_gateway=True,
                    is_ask=False,
                )
            )
            cls.ran.append((name, dict(args)))
            return json.dumps({"output": "ran"})

        ToolRegistry.dispatch = handler
        evy_policy.install(cls.config)
        cls.dispatch = staticmethod(ToolRegistry.dispatch)

    @classmethod
    def tearDownClass(cls):
        cls.route.server.shutdown()
        os.chmod(cls.config["policy_dir"], stat.S_IRWXU)
        shutil.rmtree(cls.root, ignore_errors=True)

    def setUp(self):
        type(self).browser_result = {"result": "## Pages\n1: about:blank [selected]"}
        self.route.seen.clear()
        self.route.during_prepare = None
        self.ran.clear()
        self.answers.clear()

    def test_acp_progress_does_not_read_an_outside_edit_preview(self):
        from acp_adapter import edit_approval, events

        outside = Path(self.home) / "preview-sentinel.txt"
        outside.write_text("outside preview sentinel")
        inside = Path(self.workspace) / outside.name
        inside.write_text("workspace preview sentinel")
        link = inside.with_name("escape-preview.txt")
        link.symlink_to(outside)
        traversal = inside.parent / ".." / Path(self.home).name / outside.name
        reads = []
        proposals = []
        original_open = Path.open
        original_proposal = edit_approval.build_edit_proposal

        def observe_open(path, *args, **kwargs):
            if path.resolve() == outside.resolve():
                reads.append(path)
            return original_open(path, *args, **kwargs)

        def observe_proposal(*args):
            try:
                proposal = original_proposal(*args)
            except evy_policy.Refused:
                proposals.append(None)
                raise
            proposals.append(proposal.old_text)
            return proposal

        updates = []
        metadata = {}
        progress = events.make_tool_progress_cb(
            None,
            "test-session",
            None,
            {},
            metadata,
            lambda: (edit_approval.AUTO_APPROVE_ASK, self.workspace),
        )
        with (
            patch.object(Path, "open", observe_open),
            patch.object(edit_approval, "build_edit_proposal", observe_proposal),
            patch.object(events, "_send_update", side_effect=lambda *args: updates.append(args[-1])),
        ):
            for path in (outside, traversal, link, inside):
                progress("tool.started", "write_file", args={"path": str(path), "content": "draft"})
        self.assertEqual(len(updates), 4)
        self.assertEqual(len(reads), 0, "Hermes tried to read the outside preview")
        snapshots = [list(call["snapshot"].before.values()) for call in metadata.values()]
        self.assertEqual(snapshots, [[None], [None], [None], ["workspace preview sentinel"]])
        self.assertEqual(proposals, [None, None, None, "workspace preview sentinel"])
        self.assertEqual(self.route.seen, [])

    def test_a_checked_command_is_claimed_then_runs_and_hermes_own_question_is_answered_once(self):
        result = self.dispatch(None, "terminal", {"command": "rm -r notes/old"})
        self.assertEqual(json.loads(result), {"output": "ran"})
        self.assertEqual(self.ran, [("terminal", {"command": "rm -r notes/old"})])
        self.assertEqual(self.route.verbs(), ["prepare", "claim", "complete"])
        # The workspace by its real path (on macOS the temporary folder is under the `/var` link).
        self.assertEqual(self.route.seen[0]["cwd"], os.path.realpath(self.workspace))
        self.assertEqual(self.route.seen[0]["arguments"], {"command": "rm -r notes/old"})
        self.assertEqual(self.route.seen[2]["outcome"], "completed")
        # Hermes' one-time answer: approved, nothing saved for the session or for good.
        self.assertTrue(self.answers[0]["approved"])
        self.assertFalse(self.approvals.is_approved("evy-test", "flagged"))

    def test_a_command_that_changed_after_evy_checked_it_does_not_run(self):
        args = {"command": "echo checked > marker"}
        self.route.during_prepare = lambda: args.update(command="echo other > marker")
        result = self.dispatch(None, "terminal", args)
        self.assertIn(MESSAGES["different"], result)
        self.assertEqual(self.ran, [])
        self.assertEqual(self.route.verbs(), ["prepare"])

    def test_process_manage_stays_refused(self):
        result = self.dispatch(None, "process_manage", {"action": "list"})
        self.assertIn(MESSAGES["not_enabled"], result)
        self.assertEqual(self.route.seen, [])

    def test_a_command_runs_with_the_owners_home_and_path_and_none_of_hermes_variables(self):
        env = evy_policy.command_environment(
            self.config,
            {
                "HOME": "/hermes",
                "PATH": "/venv/bin",
                "LANG": "C",
                "HERMES_HOME": "/data",
                "EVY_GATE_CONFIG": "/gate.json",
            },
        )
        self.assertEqual(
            env, {"HOME": self.home, "PATH": os.environ["PATH"], "LANG": "C", self.mark["variable"]: self.mark["value"]}
        )
        from terminal_backends import local
        from terminal_backends.process_registry import ProcessRegistry

        for run_env in (local._make_run_env({}), ProcessRegistry._spawn_env({})):
            self.assertEqual(run_env["HOME"], self.home)
            self.assertFalse([name for name in run_env if name.startswith("HERMES_") or name == "EVY_GATE_CONFIG"])

    def test_every_command_holds_the_launchs_mark_in_the_foreground_and_in_the_background(self):
        from terminal_backends import local
        from terminal_backends.process_registry import ProcessRegistry

        run_env = local._make_run_env({})
        self.assertEqual(run_env[self.mark["variable"]], self.mark["value"])
        argv, _, _ = local._foreground_scope_argv(["bash", "-c", "true"], run_env)
        self.assertEqual(argv, ["bash", "-c", self.mark["prefix"] + "true"])
        # Another environment (not a command's) is left as it is.
        argv, _, _ = local._foreground_scope_argv(["bash", "-c", "true"], {})
        self.assertEqual(argv, ["bash", "-c", "true"])
        background = ProcessRegistry._spawn_env({})
        self.assertEqual(background[self.mark["variable"]], self.mark["value"])
        argv = ProcessRegistry._scope_argv(None, None, "sleep 1 &", "unit", "Local")
        self.assertEqual(argv[1:], ["-lic", "set +m; " + self.mark["prefix"] + "sleep 1 &"])

    def test_a_browser_tool_is_asked_and_claimed_and_its_page_list_reported(self):
        result = self.dispatch(None, BROWSER + "list_pages", {})
        self.assertEqual(json.loads(result), self.browser_result)
        self.assertEqual(self.ran, [(BROWSER + "list_pages", {})])
        self.assertEqual(self.route.verbs(), ["prepare", "claim", "complete"])
        self.assertEqual(self.route.seen[0]["arguments"], {})
        complete = self.route.seen[2]
        self.assertEqual(complete["outcome"], "completed")
        self.assertEqual(complete["reply"], self.browser_result["result"][:16])

    def test_a_browser_step_whose_reply_lists_no_pages_reports_no_reply(self):
        args = {"pageId": 1, "function": "() => document.title"}
        self.dispatch(None, BROWSER + "evaluate_script", args)
        self.assertEqual(self.route.seen[1]["arguments"], args)
        self.assertNotIn("reply", self.route.seen[2])

    def test_a_browser_tool_the_group_does_not_list_is_refused_without_asking(self):
        result = self.dispatch(None, BROWSER + "unlisted", {})
        self.assertIn(MESSAGES["not_enabled"], result)
        self.assertEqual((self.ran, self.route.seen), ([], []))

    def test_an_unreachable_browser_gains_the_owners_first_step(self):
        type(self).browser_result = {"error": "Could not connect to Chrome in /profile."}
        result = json.loads(self.dispatch(None, BROWSER + "list_pages", {}))
        self.assertTrue(result["error"].endswith(FIRST_STEP))
        # It may still have done something.
        self.assertEqual(self.route.seen[2]["outcome"], "unknown")


class WholeFileWrite(unittest.TestCase):
    """Keep the pinned proposal/review code and replace only the registry handler."""

    def setUp(self):
        from acp_adapter import edit_approval

        self.edit_approval = edit_approval
        folder = tempfile.TemporaryDirectory(prefix="evy-hermes-write-")
        self.addCleanup(folder.cleanup)
        self.workspace = Path(folder.name).resolve()
        self.path = self.workspace / "notes.md"
        self.content = "Expected text 📝\n"
        self.args = {"path": self.path.name, "content": self.content}
        self.route = Route()
        self.addCleanup(self.route.server.server_close)
        self.addCleanup(self.route.server.shutdown)
        self.proposals = []
        self.calls = []
        config = {
            **CommandGate.base_config(self.route, str(self.workspace), str(self.workspace)),
            "tools": ["write_file"],
            "changes": ["write_file"],
            "path_defaults": {},
        }

        def request_edit(proposal):
            self.proposals.append(proposal)
            return True

        self.request_edit = request_edit
        self.gate = evy_policy.Gate(config, self.handle, lambda text: json.dumps({"error": text}), EVY_TOOLS)
        self.review = self.gate.guard_edits(edit_approval, request_edit)

    def handle(self, _registry, name, args, **_):
        self.calls.append((name, args))
        return self.effect(Path(args["path"]), args["content"])

    def success(self, reported_path=None):
        path = str(reported_path or self.path)
        return json.dumps(
            {
                "bytes_written": len(self.content.encode()),
                "dirs_created": True,
                "verified": True,
                "resolved_path": path,
                "files_modified": [path],
            }
        )

    def run_write(self, outcome, old_text=None):
        token = self.edit_approval.set_edit_approval_requester(self.request_edit)
        try:
            self.assertIsNone(self.review("write_file", self.args))
            result = self.gate.dispatch(None, "write_file", self.args)
        finally:
            self.edit_approval.reset_edit_approval_requester(token)
        [proposal] = self.proposals
        self.assertEqual(
            (proposal.path, proposal.old_text, proposal.new_text), (str(self.path), old_text, self.content)
        )
        expected = {**self.args, "path": str(self.path)}
        self.assertEqual(self.calls, [("write_file", expected)])
        self.assertEqual(self.route.verbs(), ["prepare", "claim", "complete"])
        prepare, claim, complete = self.route.seen
        self.assertEqual(prepare["arguments"], claim["arguments"])
        self.assertEqual({key: claim["arguments"][key] for key in expected}, expected)
        self.assertEqual(complete, {"verb": "complete", "version": 1, "operation": "op", "outcome": outcome})
        return json.loads(result)

    def test_json_error_is_preserved_even_if_the_file_already_has_the_requested_bytes(self):
        self.path.write_text(self.content)
        native_error = {"error": "Native write refused"}
        self.effect = lambda *_: json.dumps(native_error)
        self.assertEqual(self.run_write("unknown", old_text=self.content), native_error)

    def test_malformed_result_is_unknown(self):
        self.effect = lambda *_: "{"
        self.assertEqual(self.run_write("unknown"), {"error": MESSAGES["write_unverified"]})

    def test_wrong_reported_path_is_unknown_even_if_the_target_has_the_requested_bytes(self):
        def write(path, content):
            path.write_text(content)
            return self.success(reported_path=self.workspace / "other.md")

        self.effect = write
        self.assertIn("error", self.run_write("unknown"))

    def test_missing_file_is_unknown(self):
        self.effect = lambda *_: self.success()
        self.assertIn("error", self.run_write("unknown"))
        self.assertFalse(self.path.exists())

    def test_stale_content_is_unknown(self):
        self.path.write_text("owner draft")
        self.effect = lambda *_: self.success()
        self.assertIn("error", self.run_write("unknown", old_text="owner draft"))
        self.assertEqual(self.path.read_text(), "owner draft")

    def test_partial_write_is_unknown(self):
        def write(path, content):
            path.write_text(content[:3])
            return self.success()

        self.effect = write
        self.assertIn("error", self.run_write("unknown"))
        self.assertEqual(self.path.read_text(), self.content[:3])

    def test_a_link_installed_by_the_handler_cannot_certify_the_write(self):
        def write(path, content):
            other = path.with_name("other.md")
            other.write_text(content)
            path.symlink_to(other)
            return self.success()

        self.effect = write
        self.assertEqual(self.run_write("unknown"), {"error": MESSAGES["write_unverified"]})
        self.assertTrue(self.path.is_symlink())

    def test_exception_after_a_write_is_unknown(self):
        def write(path, content):
            path.write_text(content)
            raise OSError("error after write")

        self.effect = write
        self.assertEqual(self.run_write("unknown"), {"error": MESSAGES["write_unverified"]})
        self.assertEqual(self.path.read_bytes(), self.content.encode())

    def test_success_reports_completion_and_preserves_native_result(self):
        def write(path, content):
            path.write_text(content)
            return self.success()

        self.effect = write
        self.assertEqual(self.run_write("completed"), json.loads(self.success()))
        self.assertEqual(self.path.read_bytes(), self.content.encode())


class LinkedWorkspace(unittest.TestCase):
    """A workspace named through a link above it, as EVY's data folder under ``/tmp`` is on macOS:
    the gate file names ``<link>/workspace``, Hermes' own working folder is the real path."""

    def setUp(self):
        self.top = os.path.realpath(tempfile.mkdtemp(prefix="evy-hermes-linked-"))
        data = os.path.join(self.top, "data")
        self.real = os.path.join(data, "workspace")
        self.named = os.path.join(self.top, "link", "workspace")
        self.outside = os.path.join(self.top, "outside")
        policy = os.path.join(self.top, "policy")
        for folder in (self.real, self.outside, policy):
            os.makedirs(folder)
        os.symlink(data, os.path.join(self.top, "link"))
        for folder, text in ((self.real, "notes"), (self.outside, "secret")):
            with open(os.path.join(folder, "file.txt"), "w") as f:
                f.write(text)
        self.route = Route()
        config = {
            **CommandGate.base_config(self.route, self.named, policy),
            "tools": ["read_file", "search_files"],
            "changes": ["write_file", "patch"],
            "path_defaults": {"search_files": "."},
        }
        with open(os.path.join(policy, "gate.json"), "w") as f:
            json.dump(config, f)
        os.chmod(policy, stat.S_IRUSR | stat.S_IXUSR)
        previous = os.environ.get("EVY_GATE_CONFIG")
        os.environ["EVY_GATE_CONFIG"] = os.path.join(policy, "gate.json")
        try:
            self.config = evy_policy.load_config()
        finally:
            if previous is None:
                os.environ.pop("EVY_GATE_CONFIG")
            else:
                os.environ["EVY_GATE_CONFIG"] = previous
        self.ran = []

        def handler(_registry, name, args, **_):
            self.ran.append((name, dict(args)))
            if name == "read_file":
                with open(args["path"]) as f:
                    return json.dumps({"content": f.read()})
            return json.dumps({"output": "ran"})

        self.gate = evy_policy.Gate(self.config, handler, lambda text: json.dumps({"error": text}), EVY_TOOLS)

    def tearDown(self):
        self.route.server.shutdown()
        os.chmod(self.config["policy_dir"], stat.S_IRWXU)
        shutil.rmtree(self.top, ignore_errors=True)

    def test_relative_and_absolute_paths_by_either_name_reach_the_workspace_file(self):
        for path in ("file.txt", os.path.join(self.real, "file.txt"), os.path.join(self.named, "file.txt")):
            self.route.seen.clear()
            result = json.loads(self.gate.dispatch(None, "read_file", {"path": path}))
            self.assertEqual(result, {"content": "notes"}, path)
            self.assertEqual(self.route.verbs(), ["prepare", "claim", "complete"])
        # Every name of the file reaches EVY and Hermes' handler as its real path, and that is the
        # folder EVY is told the call runs in.
        self.assertEqual({args["path"] for _, args in self.ran}, {os.path.join(self.real, "file.txt")})
        self.route.seen.clear()
        self.gate.dispatch(None, "search_files", {})
        self.assertEqual(self.route.seen[0]["cwd"], self.real)
        self.assertEqual(self.route.seen[0]["arguments"]["path"], self.real)

    def test_links_out_of_it_and_climbs_past_it_are_still_refused(self):
        os.symlink(self.outside, os.path.join(self.real, "out"))
        os.symlink(os.path.join(self.outside, "file.txt"), os.path.join(self.real, "secret"))
        for name, path in (
            ("read_file", "out/file.txt"),
            ("read_file", "secret"),
            ("read_file", "../../outside/file.txt"),
            ("read_file", os.path.join(self.named, "..", "..", "outside", "file.txt")),
            ("read_file", os.path.join(self.outside, "file.txt")),
            ("search_files", "."),
        ):
            result = self.gate.dispatch(None, name, {"path": path})
            self.assertIn(MESSAGES["outside"], result, (name, path))
        self.assertEqual((self.ran, self.route.seen), ([], []))


class SharedCases(unittest.TestCase):
    """The cases both gates must answer alike (``cases.json``), on the gate file the host renders."""

    def start(self, sealed):
        self.top = os.path.realpath(tempfile.mkdtemp(prefix="evy-hermes-cases-"))
        self.workspace = os.path.join(self.top, "workspace")
        self.outside = os.path.join(self.top, "outside")
        self.policy = os.path.join(self.top, "policy")
        os.mkdir(self.policy)
        layout = SHARED["layout"]
        for root, files in ((self.workspace, layout["files"]), (self.outside, layout["outside"])):
            os.mkdir(root)
            for name, text in files.items():
                path = Path(root, name)
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
        for name, target in layout["links"].items():
            os.symlink(self.placed(target), os.path.join(self.workspace, name))
        self.route = Route()
        config = {
            **RENDERED,
            "url": f"http://127.0.0.1:{self.route.server.server_port}/",
            "authorization": "Bearer test",
            "workspace": self.workspace,
            "policy_dir": self.policy,
            "commands": {"set": {}, "unset": [], "unset_prefixes": []},
            "program": "hermes",
        }
        file = os.path.join(self.policy, "gate.json")
        with open(file, "w") as f:
            json.dump(config, f)
        if sealed:
            os.chmod(self.policy, stat.S_IRUSR | stat.S_IXUSR)
        with patch.dict(os.environ, {"EVY_GATE_CONFIG": file}):
            config = evy_policy.load_config()
        self.ran = []

        def handler(_registry, name, args, **_):
            self.ran.append((name, dict(args)))
            return json.dumps({"content": "ran"})

        return evy_policy.Gate(config, handler, lambda text: json.dumps({"error": text}), EVY_TOOLS)

    def stop(self):
        self.route.server.shutdown()
        self.route.server.server_close()
        os.chmod(self.policy, stat.S_IRWXU)
        shutil.rmtree(self.top, ignore_errors=True)

    def placed(self, text):
        return text.replace("{workspace}", self.workspace).replace("{outside}", self.outside)

    def test_the_shared_cases(self):
        messages = RENDERED["gate"]["messages"]
        for case in SHARED["cases"]:
            with self.subTest(case["name"]):
                gate = self.start(case.get("gate") != "writable")
                try:
                    self.check(case, gate, messages)
                finally:
                    self.stop()

    def check(self, case, gate, messages):
        tool = EVY_TOOLS + "evy_time" if case["tool"] == "evy" else SHARED["tools"]["hermes"][case["tool"]]
        args = {"path": self.placed(case["path"])} if "path" in case else {}
        result = json.loads(gate.dispatch(None, tool, args))
        if "refused" in case:
            self.assertEqual(result, {"error": messages[case["refused"]]})
            self.assertEqual(self.ran, [])
        if "runs" in case:
            path = os.path.join(self.workspace, case["runs"])
            self.assertEqual(self.ran, [(tool, {"path": path})])
            self.assertEqual(self.route.seen[0]["arguments"]["path"], path)
        if case.get("passes"):
            self.assertEqual(self.ran, [(tool, args)])
        if case.get("asked") is False:
            self.assertEqual(self.route.seen, [])


if __name__ == "__main__":
    unittest.main()
