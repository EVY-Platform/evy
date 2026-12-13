"""EVY execution gate for Hermes (prototype: staged by the live approval probe only, never by a
production profile).

Hermes' own checks are not a boundary EVY can rely on: reads and ordinary commands run without a
question, a saved ``command_allowlist`` entry suppresses the prompt for a flagged command, and a
plugin ``pre_tool_call`` hook that raises is logged and ignored (``tools/calls.py``). Every
registry tool (``read_file``, ``write_file``, ``patch``, ``search_files``, ``terminal``,
``process_manage``, the browser tools, MCP tools) is executed by ``ToolRegistry.dispatch``
(``tools/registry.py``), after Hermes' edit and command approvals have run or been skipped. This
module replaces that method, in the gateway process that runs the turns, with one that asks EVY
first and returns a tool error instead of calling the handler unless EVY allows the call.

It is the gateway's launcher, so there is no ungated gateway to fall back to:

  <python> evy_policy.py gateway run        (instead of ``hermes gateway run``)

Fail closed: a missing file or unreadable config stops the launch; an unreachable, failing or
malformed decision denies the call.

Every value (endpoint, credential, exempt tools, texts) comes from the JSON file named by the
``EVY_POLICY_CONFIG`` environment variable, written by the host for this launch.
"""
import json
import os
import sys
import urllib.request


def load_config():
    with open(os.environ["EVY_POLICY_CONFIG"], "rb") as f:
        return json.load(f)


def decide(config, body):
    """EVY's decision for one call; raises unless EVY answered with one."""
    request = urllib.request.Request(
        config["decision_url"],
        data=json.dumps(body, default=str).encode(),
        headers={"content-type": "application/json", "authorization": config["authorization"]},
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=config["timeout_ms"] / 1000) as response:
        return json.load(response)["decision"]


def install(config):
    """Put EVY's check in front of every registry handler."""
    from tools.registry import ToolRegistry, tool_error

    execute = ToolRegistry.dispatch
    exempt = tuple(config["exempt_prefixes"])
    allow = config["outcomes"]["allow"]
    messages = config["messages"]

    def dispatch(self, name, args, **kwargs):
        if exempt and name.startswith(exempt):
            return execute(self, name, args, **kwargs)
        try:
            decision = decide(config, {
                "runtime": config["runtime"],
                "tool": name,
                "arguments": args,
                "session": kwargs.get("session_id"),
                "process": os.getpid(),
            })
        except Exception:  # an unavailable decision is a denial, never a pass
            return tool_error(messages["unavailable"])
        if decision != allow:
            return tool_error(messages["denied"])
        return execute(self, name, args, **kwargs)

    ToolRegistry.dispatch = dispatch


if __name__ == "__main__":
    launch = load_config()
    import hermes_bootstrap  # noqa: F401  (dependency activation, as every Hermes entry point does)

    install(launch)
    from hermes_cli.main import main

    sys.argv[0] = launch["program"]
    sys.exit(main())
