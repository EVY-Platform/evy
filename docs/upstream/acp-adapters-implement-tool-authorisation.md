# ACP adapters: implementing client-decided tool authorisation, and two pi-acp issues

DRAFT, not posted. Companion to `acp-client-decided-tool-authorisation.md`. Post the implementation notes (sections 1 and 2) only after that RFD has a champion and lands as a Draft; the two pi-acp issues (sections 3 and 4) stand on their own and can go now.

Sources: pi-acp at `69377cb5` (npm 0.0.35, `dist/index.js`), Pi 1.8.0, Hermes at `2e0157dd`. Probe logs from 21 December 2026; local paths and session ids removed.

---

## 1. pi-acp: implementation note

**Target:** `svkozak/pi-acp`, GitHub issue. **Title:** `Support ACP client-decided tool authorization (RFD: <link>)`

pi-acp starts one `pi --mode rpc --no-themes` per session (`dist/index.js:176-184`) and already bridges a Pi extension's `confirm` dialog to `session/request_permission` while holding back tool call updates (`dist/index.js:1596-1597`, `1644-1655`; upstream #22, #45, and #137, which stops reporting `in_progress` before Pi's `tool_call` hook has run). The tool authorisation capability could reuse that pattern:

- When the client sets `clientCapabilities.toolAuthorization`, pass a small bundled extension to `pi` with `-e`. Its `tool_call` handler sends the call (session id, `toolCallId`, `toolName`, `input`, `ctx.cwd`) to pi-acp over the RPC channel and waits. In our probes on Pi 1.8.0 a `tool_call` handler could wait 125 s, a `{block: true, reason}` return stopped the call, and assigning onto `event.input` replaced arguments.
- pi-acp forwards it as `session/authorize_tool_call` and maps `allow` / `deny` / replaced `rawInput` back. Any error, dropped connection or cancelled turn returns a block.
- Echo `agentCapabilities.toolAuthorization` only once the bundled extension has reported in for the session. If the extension fails to load, `pi` exits (probed), which pi-acp already surfaces as an error on `session/new`.
- Emit exactly one terminal `tool_call_update` per allowed call (see section 3).

We have not built this; it is a sketch from reading the source and from our own hook, which asks over HTTP in about 110 lines and allows or blocks a call without replacing its arguments.

## 2. Hermes ACP adapter: implementation note

**Target:** `NousResearch/hermes-agent`, GitHub issue, Feature Request form (Gateway / messaging improvement); Discussions are disabled there. **Title:** `[Feature]: ACP adapter: support client-decided tool authorization (ACP RFD <link>)`

In Hermes the tool policy order is scope, then plugin `pre_tool_call`, then guardrails, then dispatch, all in `_dispatch_authorized_once` (`agent/tool_executor.py:684-751`); a call blocked there never reaches ACP (probed). ACP edit approval is already bound per ACP session through a context variable (`tools/calls.py:276-286`, `acp_adapter/edit_approval.py`), and the gateway already relays permission prompts to the ACP client (`acp_adapter/gateway_server.py:1200-1214`). A built-in authoriser in the same position as plugin hooks, active only for ACP sessions whose client set the capability, could:

- send `session/authorize_tool_call` with the call id the ACP stream uses (in our probes the hook's `tool_call_id` equalled the ACP `toolCallId`), the tool name, the arguments and the effective cwd;
- apply replaced arguments the way a `modify` directive does today;
- treat any error, timeout or malformed answer as a block. Today the plugin dispatcher fails open in two call sites (`agent/tool_executor.py:667-681`, `tools/calls.py:264-272`), so the authoriser should not go through that path unchanged.

When the client has decided a call, Hermes' own edit and command questions for it could be skipped, or carry the call id (see the separate Hermes issue on approval request ids).

## 3. pi-acp issue: a tool call with an empty id never gets its real final status

**Target:** `svkozak/pi-acp`, GitHub issue. **Title:** `Tool call with an empty id never gets its completed or failed tool_call_update`

**What happens.** A model returned a `bash` call with `"id": ""`. pi-acp sent the start but not the end:

```
model reply:   {"calls":[{"name":"bash","args":{"command":"echo empty"},"id":""}]}
session/update {"sessionUpdate":"tool_call","toolCallId":"","title":"echo empty","kind":"execute","status":"in_progress",...}
(Pi ran the command; the tool result "empty\n" went back to the model)
-- no tool_call_update with status completed or failed for this call --
```

**Why.** `tool_execution_start` uses `String(ev.toolCallId ?? crypto.randomUUID())` (`dist/index.js:1329`), which keeps `""` because `??` only replaces `null`/`undefined`. `tool_execution_update` and `tool_execution_end` both `break` on an empty id (`dist/index.js:1395-1397`, `1416-1418`). A client sees a call that never finishes, and cannot tell whether it ran.

**What it costs a client.** pi-acp also turns a `tool_execution_start` whose id is already open in the session into an update of that call. With an empty or repeated id, two overlapping calls look like one, so a client that matches the calls it authorised against the stream cannot tell one authorised call from two, one of them unauthorised. Pi emits the start before it validates the arguments, so a call that fails validation shows a start the client never authorised; with an empty id it never ends.

**Expected.** Every `tool_call` gets exactly one terminal update, with its real outcome.

**Upstream since our pin.** PR #193 (merged 8 December, after `69377cb5`; not in our copy) adds `failUnfinishedToolCalls()`, which per its description closes calls left open as `failed` when the run ends. That stops the call hanging, but a call that completed is then reported as failed. `tool_execution_end` still `break`s on an empty id on `main`.

**Smallest change.** Treat an empty id like a missing one: mint an id at `tool_execution_start` when `ev.toolCallId` is empty (or already in use in this session), keep a per-execution map from Pi's id to the minted id, and use it for the update and end events. Repeated non-empty ids from the model (also seen in our probes) are the same problem and could use the same map.

## 4. pi-acp issue: built-in slash commands act without a tool call

**Target:** `svkozak/pi-acp`, GitHub issue. **Title:** `/export and /changelog act outside the tool call and permission flow`

**What happens.** pi-acp advertises its own commands (`dist/index.js:2126-2165`). Two of them have effects with no `tool_call` and no `session/request_permission`:

- `/export` writes `pi-session-<id>.html` into the session's working directory (`dist/index.js:2656-2705`).
- `/changelog` runs `which pi` (or `where`) and `npm root -g` as child processes and reads a file (`dist/index.js:2596-2655`).

Read from source; our probe notes record `/export` writing the file, but that log was not kept. A client that audits or authorises every effect sees only `agent_message_chunk` text.

**Expected.** Either report the effect as a tool call (`kind: "edit"` for the export, with the path in `locations`), so a client can show and, with the RFD above, decide it; or let a client turn these commands off, e.g. an environment variable such as `PI_ACP_DISABLE_COMMANDS=export,changelog`, or not advertising them.

**Alternatives.** A client can refuse to send prompts starting with `/export` or `/changelog`; that relies on matching pi-acp's parsing exactly.

---

## Before posting (for the owner)

- [ ] Re-run the empty-id probe on current pi-acp `main` and update line numbers; check whether `/export` and `/changelog` still exist and still behave this way.
- [ ] Hold sections 1 and 2 until the RFD has a champion and a PR link.
- [ ] Check the trimmed log lines contain no machine paths or real session ids.
- [ ] Not verified: the pi-acp design in section 1 (not built); the `/export` probe log is missing, so section 4 rests on source.
- Upstream check (21 December 2026): pi-acp's latest release is v0.0.36 (9 December); `main` is 84 commits past our pin and has moved to `@agentclientprotocol/sdk` 2.15. No issue found for the empty id (section 3) or for `/export` and `/changelog` (section 4); both are still in the source on `main` (`src/acp/session.ts:1135`, `1211-1212`, `1239-1240`; `src/acp/agent.ts:773`, `851`), read but not run. pi-acp has no contribution guide or issue templates; Discussions are off. Hermes' plugin dispatcher still fails open on `main`; open PRs #160798, #153933, #161685 and #61902 would change that, which affects section 2.
