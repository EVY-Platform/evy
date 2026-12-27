# pi-mcp-adapter: direct tools that are there from the first turn

DRAFT, not posted. Target: `pi-mcp-adapter` (npm), GitHub issues, one for each section. Evidence: version 7.0.1 on Pi 1.12.0, run on 28 December 2026 on macOS against a stand-in model and two stand-in MCP servers, one HTTP and one stdio.

## 1. Names of direct tools with `toolPrefix: "mcp"`

**What happens.** A server `evy-schedule` with a tool `schedule_create` gives `mcp__evy-schedule_schedule_create`: the `-` stays, and one `_` is between the server and the tool.

**Why it is a problem.** Claude Code and Hermes call the same tool `mcp__evy_schedule__schedule_create`. A prompt or a permission rule written for one does not fit the other, and with one `_` the name does not say where the server's name ends.

**Ask.** Use `mcp__<server>__<tool>`, or offer it as another value of `toolPrefix`.

**What EVY does.** `pi_server_name` in `profiles.rs` names the server `evy_schedule_` in the adapter's settings, which gives the usual name.

## 2. A server whose first start failed is never started again

**What happens.** `mcp-cache.json` keeps `"discoveryFailed": true` for the server. Later sessions do not start it until its settings change, so its tools stay away after the cause is gone.

**Ask.** Try again in the next session, or after some time.

**What EVY does.** `runtimes/pi/start-pi.sh` removes the cache before Pi starts when it holds that mark.

## 3. The first turn does not wait for the direct tools

**What happens.** Without a valid cache the tools are looked up in the background, so the first request to the model can go out without them. The cache depends on the server's address and headers, so with a token that is new at each start it is never valid. Meanwhile, and as long as one server fails, the model has the `mcp` tool in spite of `disableProxyTool: true`.

**Ask.** A setting to wait for the direct tools at the start of a session, and `disableProxyTool` without exceptions.

**What EVY does.** It sets `MCP_DIRECT_TOOLS`, with which the start of a session waits, to the tools the settings already name, and starts Pi with `--exclude-tools mcp`.

## 4. A notice at each start that cannot be turned off

**What happens.** "MCP: direct tools refreshed (+N, ~0, -0)" is shown in the first session of each start. pi-acp sends it to its client as a part of the reply.

**Ask.** A setting for it, like `notifyOnStartupConnect`.

**What EVY does.** `acp/text.rs` writes what an extension tells the user to the log and leaves it out of the reply. Notices of other extensions go there too.

## 5. Some failed calls look successful

**What happens.** A direct tool returns a failure in `details.error`. Only some kinds are then marked as an error for Pi (`tool_error`, `call_failed`). `server_unavailable`, `init_failed`, `auth_required`, `not_connected` and `aborted` are not.

**Ask.** Mark every result with `details.error` as an error.

**What EVY does.** `runtimes/pi/evy-hook.ts` marks them, and reports the call as failed.

## 6. A server's question does not say which call it is about

**What happens.** A form of a server becomes three dialogs in a row: "Continue", one for each field, and "Submit" (`elicitation-handler.ts`). Each has only a title. The first and the last name the server in it, the ones between do not, and none has the id of the tool call that waits.

**Why it is a problem.** Through pi-acp each becomes a permission request. A client that has already decided about that call has to recognise the three titles, and with two calls to one server at once it can only count them.

**Ask.** Give the three dialogs the call's id and the server's name, or put a form with one field in one dialog.

**What EVY does.** `approval/google.rs` follows the three steps by the titles in `config/contracts/tool-facts.json`, and gives one answer for each call it allowed.

## Before posting (for the owner)

- [ ] Run it again on the latest release, and look for issues that say the same.
- [ ] Section 5 is read from the source for the kinds that are not marked. Only `tool_error` was run.
