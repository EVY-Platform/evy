# ACP RFD: client-decided tool authorisation

DRAFT, not posted. Target: `agentclientprotocol/agent-client-protocol`, an RFD opened as a pull request adding `docs/rfds/client-tool-authorization.mdx`, following `docs/rfds/about.mdx` and `docs/rfds/TEMPLATE` as of 21 December 2026 (RFDs land in Draft only if a core team member champions them). Everything below the line is the file as it would be submitted. US spelling ("authorization") is used inside the RFD to match the schema; this note is British.

---

```
---
title: "Client-decided tool authorization"
---
```

Author(s): [githubhandle](url)

## Elevator pitch

> What are you proposing to change?

- A Client capability under which the Agent asks the Client to decide **every** tool call before running it, and reports how each allowed call ended.
- The Client answers allow, deny with a reason, or allow with replaced arguments. No answer means the call does not run.
- The Agent keeps executing its own tools, as ACP v2 intends. Only the decision moves to the Client.

## Status quo

> How do things work today and what problems does this cause? Why would we change things?

`session/request_permission` is Agent-initiated: the Agent "MAY request permission" when it judges a call sensitive. A Client that must enforce its user's rules (saved grants, prohibitions, an audit log, the same answer across several Agents) never sees the calls the Agent chose not to ask about, cannot change a call's arguments, and learns the outcome only from display updates.

v2 removes the Client `fs/*` and `terminal/*` surface (`docs/rfds/v2/client-filesystem-terminal-capabilities.mdx`), which let a Client see and refuse file and command effects itself, for Agents that used it. That is a sound change, since few Clients or Agents did, but it leaves no place in the protocol where a Client can enforce policy on the Agent's own tools.

So Clients that need it install a native hook per Agent. We run a desktop host that drives two Agents over ACP and does exactly this: a Pi extension on `tool_call`, and a Hermes plugin on `pre_tool_call`, 110 to 125 lines each, both posting to a local HTTP endpoint. It works, but each hook depends on one Agent's extension API, its load and error semantics, and on that Agent continuing to report every call. Examples from our probes (Pi 1.8.0 with pi-acp `69377cb5`, Hermes at `2e0157dd`):

- Hermes skips a plugin that fails to import and keeps running tools; a `pre_tool_call` returning `{"action": "block"}` with no message lets the call run.
- Pi skips a configured extension path that does not exist; a throw in `session_start` is swallowed.
- pi-acp does not send the final `tool_call_update` of a call whose id is empty, so the Client cannot see that it completed.
- Hermes' own `session/request_permission` cards carry ids (`perm-check-N`, `edit-approval-N`) unrelated to the tool call they are about.

Prior art: #2068 ("propose tool interception", closed by its author the same day without discussion) proposed before and after checkpoints with result replacement. This RFD is narrower: before only, plus an outcome report.

## What we propose to do about it

> What are you proposing to improve the situation?

1. **Capability.** The Client sets `clientCapabilities.toolAuthorization: {}` in `initialize`. An Agent that supports it echoes `agentCapabilities.toolAuthorization: {}`. If the Agent does not echo it, the Client knows calls are not being sent and can refuse to prompt.
2. **Request.** Before running any tool call in a session, including MCP tools, tools nested inside other tools and calls made by subagents it reports, the Agent sends `session/authorize_tool_call` and waits for the answer.
3. **Answer.** `allow`, optionally with `rawInput` keys to overwrite before running; or `deny` with a `reason` the Agent passes to the model as the tool result.
4. **Outcome.** For every allowed call, the Agent sends exactly one terminal `tool_call_update` (`completed` or `failed`) with the same `toolCallId`. A denied call is not reported as run.
5. **Failure.** An error response, a malformed answer, a dropped connection or a cancelled turn is a deny. The Agent MUST NOT run the call, and MUST NOT time out into an allow.

## Shiny future

> How will things play out once this feature exists?

A Client writes one policy engine against ACP and gets the same decisions on every Agent that implements the capability, with no per-Agent plugin to install, keep loaded and keep compatible. Agents keep their sandboxes, tools and own approval UI for users without such a Client.

## Implementation details and plan

> Tell me more about your implementation. What is your detailed implementation plan?

Worked example: the wire our host uses today between its hooks and itself, and the ACP shape it would become.

| Today (hook to host, HTTP) | Proposed ACP |
| --- | --- |
| `{"version": 2, "verb": "attach", "session_id"}` once per session start; `200 {}` | Not needed: the capability is negotiated at `initialize` and sessions are known from `session/new` and `session/load`. Today the hook attaches while `session/new` is still in flight, before the Client has the session id, so the Client can only match an attach to its open by order |
| `{"verb": "check", "session_id", "tool_call_id", "tool", "arguments"}` | Agent to Client request `session/authorize_tool_call` |
| `200 {"decision": "allow", "operation", "arguments"?, "result": bool}` or `200 {"decision": "deny", "reason"}` | Response `{"outcome": "allow", "rawInput"?}` or `{"outcome": "deny", "reason"}` |
| `{"verb": "report", "operation", "outcome": "completed" \| "failed", "result"?}` | The terminal `tool_call_update` the Agent already sends, made mandatory |

```json
{"jsonrpc": "2.0", "id": 7, "method": "session/authorize_tool_call",
 "params": {"sessionId": "sess_1", "toolCallId": "call_42", "name": "write",
            "kind": "edit", "cwd": "/abs/session/dir",
            "rawInput": {"path": "notes.txt", "content": "hello\n"}}}
{"jsonrpc": "2.0", "id": 7, "result": {"outcome": "allow",
            "rawInput": {"path": "/abs/session/dir/notes.txt"}}}
{"jsonrpc": "2.0", "id": 8, "result": {"outcome": "deny",
            "reason": "The user does not allow writes outside the project."}}
```

Field notes:

- `toolCallId` MUST be non-empty and unique within the session; the Agent sends the same id on its `tool_call` updates. Our probes saw models emit empty and repeated ids, so the Agent has to mint its own when the model's is unusable.
- `name` is the programmatic tool name (`docs/rfds/tool-call-name.mdx`). `rawInput` is the full argument object the tool will receive.
- `cwd` is the absolute directory relative paths in `rawInput` resolve against for this call. Without it a Client cannot know which file a relative path names after a `cd` in an earlier command. This matches the absolute `cwd` that #2853 proposes for command permission subjects.
- Replacement keys are shallow-merged into `rawInput`. Pi (assign onto `event.input`) and Hermes (`{"action": "modify", "args"}`) already support this natively. Our host uses it to pin a checked file path to an absolute path, and to prefix commands with an environment.
- The Agent SHOULD emit the `tool_call` (pending) before the request, so the Client can show it.

Plan: land as a Draft behind an `unstable` feature flag; prototype in pi-acp and Hermes' ACP adapter (both already have the hook points); decide v1 backport versus v2 only before Preview.

## Frequently asked questions

> What questions have arisen over the course of authoring this document or during subsequent discussions?

### How does this relate to `session/request_permission`?

It complements it. `request_permission` stays the way an Agent asks the user something it decided to ask. With `toolAuthorization` the Client decides first, on every call. Open question: when both are on, should the Agent skip its own question for a call the Client allowed, or send it with `subject: tool_call` naming the `toolCallId` so the Client can answer it consistently?

### Why not an MCP server the Client exposes, as v2 suggests for fs and terminal?

That gives the Agent extra tools; it does not govern the Agent's own tools, which is where the effects happen.

### Why not a proxy (`docs/rfds/proxy-chains.mdx`)?

A proxy sees ACP messages, and tool execution happens inside the Agent between them. It can observe a `tool_call` but not stop it.

### Why not send the Client's rules to the Agent instead (see #3003 and #2853)?

Useful and complementary, but rules that need the Client's state (saved grants, the user's answer to a question, a file's version at decision time) cannot be expressed as a static Agent setting.

### What about latency?

One round trip per call. In our probes a local stub answered in about 1 ms; questions to the user take as long as the user takes, so the Agent must not impose a short timeout. Hermes' plugin hook timeout (30 s default, 600 s maximum) is an example of what has to be configurable or absent.

### What alternative approaches did you consider, and why did you settle on this one?

Per-Agent hooks (what we run today, see Status quo); Client-side `fs`/`terminal` (removed in v2); before-and-after interception with result replacement (#2068), which is more than we need; a separate outcome message, which we left out because the terminal `tool_call_update` already carries the status.

### Open questions

- Should the outcome be a separate request so the Client can acknowledge receipt, or is the terminal update enough?
- Batched or parallel tool calls: one request per call, or a batch request?
- Should an Agent be allowed to advertise the capability for a subset of tools, or is it all or nothing? We think all or nothing.

## Revision history

Initial draft.

---

## Before posting (for the owner)

- [ ] Fill in the author line, and choose a file name and method name; check `docs/rfds/` for naming conventions at the time.
- [ ] Ask on the ACP Zulip whether a core team member would champion it, and whether #2068's author is still interested; consider building on that PR rather than competing with it.
- [ ] Re-read open PRs #2853 (command subject with `cwd`) and #3003 (permission config category) and the v2 `tool-calls` page; the FAQ answers depend on their current state.
- [ ] Remove the probe specifics from Status quo if they read as complaints about Pi or Hermes; link the separate issues instead once they exist.
- [ ] Not verified: v2 is in Preview (moved 20 November 2026, PR #2961), not frozen, so the method name and capability shape may need to follow v2 conventions.
- Upstream check (21 December 2026, `main` last pushed 16 December): no open RFD for Client-decided authorisation of every call; #2068 closed unmerged; v2 Client fs/terminal removal is in Preview. Our pins use older SDKs (pi-acp `69377cb5` bundles `@agentclientprotocol/sdk` 0.26.0, Hermes `agent-client-protocol` 0.9.0); current releases are 2.15.0 (pi-acp `main` has moved to it) and 1.1.0. Related open PRs: #2853, #3003; Discussion #2125 (permission refusal provenance) could not be read.
