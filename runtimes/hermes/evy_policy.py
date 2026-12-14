"""EVY's gate for Hermes' native tools, and the launcher of the gateway that runs them.

The host stages this file read-only, outside both of Hermes' writable folders, and launches the
gateway through it only while a native tool group is on and the staged copy matches the digest
EVY packaged:

  <python> evy_policy.py gateway run        (instead of ``hermes gateway run``)

Hermes' own checks are no boundary EVY can rely on: reads and ordinary commands run without a
question, a saved ``command_allowlist`` entry suppresses the question for a flagged command, a
chat in a permissive edit mode skips the edit review, and a plugin ``pre_tool_call`` hook that
raises is logged and ignored. Every registry tool, MCP tools included, runs through
``ToolRegistry.dispatch`` in the gateway process, after Hermes' own approvals ran or were skipped.
This module replaces that method with one that, for each call:

- passes EVY's own MCP tools through (EVY's tool server checks them itself);
- refuses every other tool that is not an enabled native tool, without asking;
- for an enabled file tool, resolves the paths it touches to absolute workspace paths, refuses
  any that leave the workspace or pass through a link, and asks EVY (``prepare``) with those
  arguments, the working directory and, for a change, the exact version reviewed in the native question;
- for a command (``terminal``), asks EVY with the call's own arguments and the workspace;
- just before the handler runs, rebuilds the same arguments from the file as it is now, refuses
  if they differ (a stale diff), ``claim``s the operation and only then runs Hermes' handler on
  the resolved absolute paths, then reports the outcome (``complete``).

A command runs as the owner, in the workspace: its environment has the owner's ``HOME`` and
``PATH`` and none of Hermes' own variables or this gate's (``_make_run_env`` is wrapped). If
Hermes flags a command EVY already let through and asks about it, the gate gives Hermes' one-time
answer ("once") for that exact command: nothing is saved for the session or for good. Hermes'
own floor still refuses what it always refuses. ``process_manage`` stays refused, and saved
command exceptions are emptied at every start and never consulted. In Phase 1 a command can reach
whatever the owner can: EVY's check is information about what it touches, not a boundary.

Fail closed: the gateway exists only through this launcher; an unreadable config stops the
launch; a policy directory the gateway could write to turns every native tool off; an
unreachable, failing or malformed answer from EVY denies the call.

Everything the gate needs (endpoint, credential, protocol names, tools, texts) is in the JSON file
the host writes beside it for this launch; ``EVY_GATE_CONFIG`` names that file.
"""
from collections import Counter
from contextvars import ContextVar
import hashlib
import json
import os
import stat
import sys
import threading
import urllib.request
import uuid


class Refused(Exception):
    """A refusal whose text the model sees as the call's result."""


def load_config():
    with open(os.environ["EVY_GATE_CONFIG"], "rb") as f:
        config = json.load(f)
    if os.access(config["policy_dir"], os.W_OK):
        # The gate and its credential must be out of reach of what the gate checks.
        print(f"{config['policy_dir']} is writable: EVY's gate keeps native tools off", file=sys.stderr)
        config["tools"] = []
    return config


# ---------------------------------------------------------------------------------------------
# The permission route
# ---------------------------------------------------------------------------------------------


def ask(config, verb, fields, timeout_ms):
    """EVY's answer to one call; raises unless EVY answered."""
    protocol = config["protocol"]
    body = {protocol["version_field"]: protocol["version"], protocol["verb_field"]: verb, **fields}
    request = urllib.request.Request(
        config["url"],
        data=json.dumps(body, default=str).encode(),
        headers={"content-type": "application/json", "authorization": config["authorization"]},
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=timeout_ms / 1000) as response:
        answer = json.load(response)
    if not isinstance(answer, dict):
        raise ValueError("EVY sent no answer")
    return answer


def refusal(config, reason):
    messages = config["gate"]["messages"]
    if reason in config["protocol"]["unavailable_reasons"]:
        return messages["unavailable"]
    return messages["denied"]


def canonical(value):
    return json.dumps(value, sort_keys=True, default=str)


# ---------------------------------------------------------------------------------------------
# Workspace confinement
# ---------------------------------------------------------------------------------------------


def located(fd):
    """Where an open descriptor really is: from /proc on Linux, from F_GETPATH on macOS."""
    if sys.platform == "darwin":
        import fcntl

        return os.fsdecode(fcntl.fcntl(fd, fcntl.F_GETPATH, bytes(1024)).split(b"\0", 1)[0])
    return os.readlink(f"/proc/self/fd/{fd}")


def inside_root(config, actual):
    root = os.path.realpath(config["workspace"])
    return actual == root or actual.startswith(root + os.sep)


def resolve(config, raw):
    """The absolute path a tool argument names, relative paths against the workspace."""
    if not isinstance(raw, str) or not raw.strip():
        raise Refused(config["gate"]["messages"]["outside"])
    path = os.path.expanduser(raw.strip())
    if not os.path.isabs(path):
        path = os.path.join(config["workspace"], path)
    return os.path.normpath(path)


def components(config, absolute):
    root = os.path.normpath(config["workspace"])
    if absolute == root:
        return []
    if not absolute.startswith(root + os.sep):
        raise Refused(config["gate"]["messages"]["outside"])
    parts = absolute[len(root) + 1:].split(os.sep)
    if any(part in ("", ".", "..") for part in parts):
        raise Refused(config["gate"]["messages"]["outside"])
    return parts


def open_dir(config, absolute):
    """The workspace directory ``absolute``, opened one component at a time without following a
    link; None when part of it does not exist."""
    fd = os.open(config["workspace"], os.O_RDONLY | os.O_DIRECTORY)
    try:
        for part in components(config, absolute):
            try:
                child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            except FileNotFoundError:
                os.close(fd)
                return None
            except OSError:
                raise Refused(config["gate"]["messages"]["outside"])
            os.close(fd)
            fd = child
        if not inside_root(config, located(fd)):
            raise Refused(config["gate"]["messages"]["outside"])
        return fd
    except BaseException:
        os.close(fd)
        raise


def open_file(config, absolute):
    """A regular workspace file opened for reading without following a link; None if missing."""
    parent = open_dir(config, os.path.dirname(absolute))
    if parent is None:
        return None
    try:
        try:
            fd = os.open(os.path.basename(absolute), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        except FileNotFoundError:
            return None
        except OSError:
            raise Refused(config["gate"]["messages"]["outside"])
        if not stat.S_ISREG(os.fstat(fd).st_mode) or not inside_root(config, located(fd)):
            os.close(fd)
            raise Refused(config["gate"]["messages"]["outside"])
        return fd
    finally:
        os.close(parent)


def check_path(config, absolute):
    """``absolute`` stays in the workspace through directories only, and is not itself a link."""
    if os.path.normpath(absolute) == os.path.normpath(config["workspace"]):
        # search_files defaults to the workspace root, whose parent is outside it.
        opened = open_dir(config, absolute)
        if opened is None:
            raise Refused(config["gate"]["messages"]["outside"])
        os.close(opened)
        check_tree(config, absolute)
        return
    parent = open_dir(config, os.path.dirname(absolute))
    if parent is None:
        return
    try:
        try:
            info = os.stat(os.path.basename(absolute), dir_fd=parent, follow_symlinks=False)
        except FileNotFoundError:
            return
        if stat.S_ISLNK(info.st_mode):
            raise Refused(config["gate"]["messages"]["outside"])
        if stat.S_ISDIR(info.st_mode):
            os.close(open_dir(config, absolute))
            check_tree(config, absolute)
    finally:
        os.close(parent)


def check_tree(config, absolute):
    """No link anywhere below a directory a search would walk."""
    for top, dirs, files in os.walk(absolute, followlinks=False):
        for name in dirs + files:
            if os.path.islink(os.path.join(top, name)):
                raise Refused(config["gate"]["messages"]["outside"])


def version(config, absolute):
    """The version of a workspace file EVY compares at claim: whether it exists, and its digest."""
    fd = open_file(config, absolute)
    if fd is None:
        return {"exists": False, "sha256": None}
    try:
        digest = hashlib.sha256()
        while chunk := os.read(fd, 1 << 16):
            digest.update(chunk)
        return {"exists": True, "sha256": digest.hexdigest()}
    finally:
        os.close(fd)


# ---------------------------------------------------------------------------------------------
# The gate
# ---------------------------------------------------------------------------------------------


def decided(config, name, args):
    """The arguments EVY decides on: the call's own with every path resolved and, for a change,
    the version of the file it changes. Rebuilt the same way at claim."""
    keys = config["gate"]["argument_keys"]
    changes = set(config["changes"])
    resolved = dict(args)
    if name in config["path_defaults"] and keys["path"] not in resolved:
        resolved[keys["path"]] = config["path_defaults"][name]
    # Arguments that would reach past the one workspace path EVY checks: a multi-file (V4A) patch
    # body, or a cross-profile write.
    if any(resolved.get(key) for key in config["refused_arguments"].get(name) or []):
        raise Refused(config["gate"]["messages"]["different"])
    if name in config["command_tools"]:
        return resolved
    path = resolve(config, resolved[keys["path"]])
    check_path(config, path)
    resolved[keys["path"]] = path
    if name in changes:
        resolved[keys["target"]] = version(config, path)
    return resolved


def preview_matches(config, proposal, baseline):
    """Compare raw bytes with the baseline and decoded text with Hermes' preview."""
    fd = open_file(config, proposal.path)
    if fd is None:
        return not baseline["exists"] and proposal.old_text is None
    with os.fdopen(fd, "rb") as source:
        raw = source.read()
    # Hermes reads utf-8-sig in universal newline mode. Fail closed on invalid UTF-8.
    text = raw.decode("utf-8-sig").replace("\r\n", "\n").replace("\r", "\n")
    return hashlib.sha256(raw).hexdigest() == baseline["sha256"] and text == proposal.old_text


def command_environment(config, env):
    """A command's environment: Hermes', without Hermes' own variables, with the owner's ``HOME``
    and ``PATH``."""
    commands = config["commands"]
    prefixes = tuple(commands["unset_prefixes"])
    kept = {name: value for name, value in env.items()
            if name not in commands["unset"] and not name.startswith(prefixes)}
    return {**kept, **commands["set"]}


class Permitted:
    """The commands EVY let through and that are running now: Hermes' own question about one of
    them gets its one-time answer."""

    def __init__(self):
        self.lock = threading.Lock()
        self.commands = Counter()

    def add(self, command):
        with self.lock:
            self.commands[command] += 1

    def remove(self, command):
        with self.lock:
            self.commands[command] -= 1
            if self.commands[command] <= 0:
                del self.commands[command]

    def __contains__(self, command):
        with self.lock:
            return self.commands[command] > 0


def install_commands(config, permitted):
    """Commands run as the owner, and Hermes' question about a command EVY let through is
    answered once."""
    from approval import gate as approvals
    from terminal_backends import local

    make_run_env = local._make_run_env
    local._make_run_env = lambda env: command_environment(config, make_run_env(env))

    ask_human = approvals._ask_human

    def answered(spec, *, command, description, session_key, **rest):
        if spec is approvals._COMMAND_GATE and command in permitted:
            # What Hermes does for "once": nothing saved, the denial tally reset.
            return approvals._user_approved(session_key, description)
        return ask_human(spec, command=command, description=description, session_key=session_key, **rest)

    approvals._ask_human = answered


def install(config):
    """Put EVY's check in front of every registry handler."""
    from tools.mcp.schema import mcp_prefixed_tool_name
    from tools.registry import ToolRegistry, tool_error

    execute = ToolRegistry.dispatch
    gate = config["gate"]
    messages = gate["messages"]
    keys = gate["argument_keys"]
    protocol = config["protocol"]
    enabled = set(config["tools"]) - set(config["blocked"])
    changes = set(config["changes"])
    commands = set(config["command_tools"]) & enabled
    permitted = Permitted()
    if commands:
        install_commands(config, permitted)
    probe = config["gate"]["argument_keys"]["path"]
    sample = mcp_prefixed_tool_name(config["mcp_server"], probe)
    evy_tools = sample[: len(sample) - len(probe)]  # Hermes' prefix of every tool of EVY's server

    # The pinned tools.calls imports this guard inside each call. Keep the native
    # approval local to that call, separate from EVY's prepare and claim.
    from acp_adapter import edit_approval
    from gateway.session_local_editor import request_editor_edit

    require = edit_approval.maybe_require_edit_approval
    reviewed = ContextVar("evy_reviewed_edit", default=None)

    def review(name, args):
        reviewed.set(None)
        if name not in changes:
            return require(name, args)
        if name not in enabled:
            return tool_error(messages["not_enabled"])
        if edit_approval._EDIT_APPROVAL_REQUESTER.get() is not request_editor_edit:
            return tool_error(messages["permissive_editor"])
        try:
            # Resolve and confine the path before Hermes reads a preview. Build
            # the proposal from exactly the arguments the handler would receive.
            checked = decided(config, name, args)
            snapshot = canonical(checked)
            baseline = checked.pop(keys["target"])

            def ask_once(proposal):
                if proposal.path != checked[keys["path"]] or proposal.paths:
                    return False
                if not preview_matches(config, proposal, baseline):
                    return False
                if not request_editor_edit(proposal):
                    return False
                reviewed.set((name, snapshot))
                return True

            # Leave proposal construction, denial text and guard errors to the pinned
            # adapter. A guard returning without a real approval leaves no binding.
            token = edit_approval.set_edit_approval_requester(ask_once)
            try:
                return require(name, checked)
            finally:
                edit_approval.reset_edit_approval_requester(token)
        except Refused as refused:
            return tool_error(str(refused))
        except Exception:
            return tool_error(messages["unavailable"])

    edit_approval.maybe_require_edit_approval = review

    def gated(self, name, args, kwargs):
        args = args if isinstance(args, dict) else {}
        approval = reviewed.get()
        reviewed.set(None)
        arguments = decided(config, name, args)
        if name in changes and approval != (name, canonical(arguments)):
            raise Refused(messages["changed"])
        try:
            answer = ask(config, protocol["verbs"]["prepare"], {
                "session_id": str(kwargs.get("session_id") or ""),
                "tool_call_id": uuid.uuid4().hex,
                "tool": name,
                "arguments": arguments,
                "cwd": config["workspace"],
            }, config["timeouts_ms"]["prepare"])
        except Exception:
            raise Refused(messages["unavailable"])
        operation, permit = answer.get(gate["operation_field"]), answer.get(gate["permit_field"])
        if answer.get(gate["decision_field"]) != gate["proceed"] or not isinstance(operation, str) \
                or not isinstance(permit, str):
            raise Refused(refusal(config, answer.get(gate["reason_field"])))

        # Immediately before the effect: the same operation, on the file as it is now.
        final = decided(config, name, args)
        if canonical(final) != canonical(arguments):
            stale = {**final, keys["target"]: None} == {**arguments, keys["target"]: None}
            raise Refused(messages["changed"] if stale else messages["different"])
        try:
            claim = ask(config, protocol["verbs"]["claim"], {
                "operation": operation, "permit": permit, "arguments": final,
            }, config["timeouts_ms"]["call"])
        except Exception:
            raise Refused(messages["unavailable"])
        if claim.get(gate["claimed_field"]) is not True:
            raise Refused(refusal(config, claim.get(gate["reason_field"])))

        run = {name_: value for name_, value in final.items() if name_ != keys["target"]}
        outcome = protocol["outcomes"]["unknown"]
        try:
            # A file can change while EVY commits the claim.
            if name in changes and version(config, run[keys["path"]]) != final[keys["target"]]:
                raise Refused(messages["changed"])
            command = run.get(keys["command"]) if name in commands else None
            if isinstance(command, str):
                permitted.add(command)
            try:
                result = execute(self, name, run, **kwargs)
            finally:
                if isinstance(command, str):
                    permitted.remove(command)
            outcome = protocol["outcomes"]["completed"]
            return result
        finally:
            try:
                ask(config, protocol["verbs"]["complete"], {"operation": operation, "outcome": outcome},
                    config["timeouts_ms"]["call"])
            except Exception:
                pass

    def dispatch(self, name, args, **kwargs):
        if name.startswith(evy_tools):
            return execute(self, name, args, **kwargs)
        if name not in enabled:
            return tool_error(messages["not_enabled"])
        try:
            return gated(self, name, args, kwargs)
        except Refused as refused:
            return tool_error(str(refused))
        except Exception:  # a gate that cannot decide denies, never passes
            return tool_error(messages["unavailable"])

    ToolRegistry.dispatch = dispatch


if __name__ == "__main__":
    launch = load_config()
    import hermes_bootstrap  # noqa: F401  (dependency activation, as every Hermes entry point does)

    install(launch)
    from hermes_cli.main import main

    sys.argv[0] = launch["program"]
    sys.exit(main())
