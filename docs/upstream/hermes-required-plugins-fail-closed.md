# Hermes: required plugins that fail closed, and approval requests bound to their tool call

DRAFT, not posted. Target: `NousResearch/hermes-agent`. Requests (a) and (b) are already proposed upstream, so they go in as a **comment** on existing threads. (c), (d) and (e) are **new issues** using the "Feature Request" form (`.github/ISSUE_TEMPLATE/feature_request.yml`: Problem or Use Case, Proposed Solution, Alternatives Considered, Feature Type, Scope). GitHub Discussions are disabled on this repository. Not a security report: `SECURITY.md` §2.5 and §3.2 treat plugins and hooks as operator-reviewed, not as a boundary.

Evidence: probes on 21 December 2026 against Hermes 1.0.0 at `2e0157dd` (`hermes acp` plus `hermes gateway run`, macOS, Python 3.14.9) with a scripted model. Source lines are from that commit. Plugin names, paths and session ids are replaced.

Shared context line for each post: *We run Hermes over ACP behind a desktop host that decides every tool call. A small plugin's `pre_tool_call` asks the host and returns `block` or `modify`. Hermes already fails closed when that callback raises or times out (`hermes_cli/plugins_dispatch.py:359-383`), which works well for us.*

---

## Post 1: comment on #61902 (cross-link from #141420 and #138738)

> Following up with probe results on `2e0157dd` (v1.0.0), in case they help review. Three paths still run a call as if a guard plugin were absent:
>
> 1. **Plugin fails to import.** Listed in `plugins.enabled`, import raises. Hermes logs `Failed to load plugin 'guard': import failure on purpose` (`hermes_cli/plugins_loader.py:706-727`) and carries on. A `terminal` call `echo RAN-WITHOUT-PLUGIN > noplugin.txt` then ran: ACP showed `"status": "completed"` and the file exists.
> 2. **Dispatcher raises.** `agent/tool_executor.py:667-681` ("Hook failures never block") and `tools/calls.py:264-272` proceed on any exception (#141420). From source; we did not inject this fault.
> 3. **Bare block.** `{"action": "block"}` with no message, or a non-dict return, is ignored (`hermes_cli/plugins.py:1316-1317`, `1332-1334`); both calls ran. Separate issue: <link to Post 2>.
>
> As we read it, `required_pre_tool_call` here covers 1 and 3 for us. For 2, does the new path still sit inside the two `except Exception` blocks above, or do they now block for a required plugin? We will test build `0cefe262` against our hook and report back.

(Only post the last sentence once the test has been run.)

---

## Post 2: new issue

**Title:** `[Feature]: pre_tool_call: treat {"action": "block"} without a message, or a non-dict return, as a block`

**Feature Type:** Performance / reliability. **Scope:** Small (single file, < 50 lines).

**Problem or Use Case.** `_get_pre_tool_call_directive_details` skips a non-dict result (`hermes_cli/plugins.py:1316-1317`) and a `block` whose message is missing or empty (`1332-1334`, "A block directive requires a message"). A plugin author who writes `return {"action": "block"}` gets a call that runs. Reproduced with a hook returning `{"action": "block"}` before `terminal` `echo nomsg > nomsg.txt`, and one returning `"not a dict"` before `echo garbage > garbage.txt`: both showed `"status": "completed"` on ACP and both files exist. With a message, the same block stops `write_file`, `terminal` and an MCP browser tool, and the call never appears on ACP.

**Proposed Solution.** A `block` with no usable message blocks with a default message (e.g. `"Blocked by plugin '<name>'"`). Optionally, a non-`None`, non-dict return from `pre_tool_call` is logged as a warning, and blocks when the plugin is marked required (#61902). The same fix was proposed for shell hooks in #27231 (closed unmerged).

**Alternatives Considered.** Documenting that a message is mandatory: the failure is silent, so documentation alone does not help the author who gets it wrong.

---

## Post 3: new issue

**Title:** `[Feature]: ACP approval requests: carry the originating tool call id, and a way to bind the exact command`

**Feature Type:** Gateway / messaging improvement. **Scope:** Small to medium.

**Problem or Use Case.** A client that already decided a tool call wants to answer Hermes' own question about that call consistently (or show the user which call it is about).

- Command questions use `perm-check-N` (`acp_adapter/permissions.py:54-64`), edit questions `edit-approval-N` (`acp_adapter/edit_approval.py:238-250`). Neither names the tool call. In our probe, call `c_odd` produced `"toolCallId": "perm-check-1"` and call `c_deny_edit` produced `"edit-approval-2"`.
- On the gateway path the command is a display copy from `redact_approval_display` (`approval/gate.py:1155-1166`, used at `acp_adapter/gateway_server.py:1210-1214`). For `rm -rf ./junk4` + five newlines + `echo done          spaced` + U+200B, `rawInput.command` was `rm -rf ./junk4\n⟨+4 blank lines⟩\necho done          spaced\u200b zero-width`. Redacting for display is right, but the client cannot compare it with the call. Edit questions are fine: `rawInput.arguments` equalled the checked arguments.

**Proposed Solution.** Add the originating tool call id, e.g. `toolCall._meta.hermes.toolCallId`. Next to the display copy, add the SHA-256 of the exact command that will run (e.g. `_meta.hermes.commandSha256`), so a client can bind without secrets on the wire. Related: #120788 (create the card as a pending `tool_call`) would pair well with this.

**Alternatives Considered.** Matching on title or content: breaks on redaction and whitespace rewriting, and is ambiguous for two identical commands in one session.

---

## Post 4: new issue

**Title:** `[Feature]: Give Python pre_tool_call hooks the directory relative paths resolve against`

**Feature Type:** Developer experience. **Scope:** Small.

**Problem or Use Case.** Plugin `pre_tool_call` receives `tool_name, args, task_id, session_id, tool_call_id, turn_id, api_request_id, middleware_trace, conversation_id` (from our probe log), but no directory. File tools resolve a relative path against the session's recorded terminal cwd first (`terminal_backends/workspace_paths.py:187-203`, `323-349`), which an earlier `cd` can change. A hook that resolves `notes.txt` against the session folder may judge a different file from the one Hermes writes. From source; we did not probe a `cd` followed by a relative write. #146570 and #128265 address the same gap for shell hooks only.

**Proposed Solution.** Pass `cwd`, the absolute base `_resolve_base_dir(task_id)` returns, to `pre_tool_call` (and `post_tool_call`). Callbacks that do not take it already accept `**kwargs`.

**Alternatives Considered.** Hooks rewriting every relative path to absolute: needs the same directory.

---

## Before posting (for the owner)

- [ ] The owner's account already commented on #61902 and #138738 on 19 December; Post 1 should read as a follow-up, not a repeat. Test #61902's build `0cefe262` first if possible.
- [ ] #61902 requires every owned callback to return an explicit `allow`; our hook returns `None` to allow, so it would need a one-line change to test that build.
- [ ] Re-run the import-failure and bare-block probes on current `main` and the latest release; update the commit and line numbers.
- [ ] Do not attach a `hermes debug share` link; it uploads logs with local paths.
- [ ] Not verified: (b) and (e) are from source only; a listed plugin whose folder is missing was not probed.
- Upstream check (21 December 2026): baseline `2e0157dd` is the `v1.0.0` tag; latest release `v1.0.8` (20 December). Still present on `main` (read, not run): dispatcher fail-open in both call sites (`agent/tool_executor.py:645`, `tools/calls.py:278`), bare-block skip (`hermes_cli/plugins.py:1352`), `perm-check-N` ids (`acp_adapter/permissions.py:61`); per the research pass also `edit-approval-N` and no cwd for Python hooks. Open, unmerged: #61902 (required pre-tool policies), #160798, #136724, #153933, #161685 (fail closed on dispatch errors), #106257 (required lifecycle hooks), #138738, #141420 (issues). #118844 (merged) already made a raising callback block. No existing issue found for (c), (d) or Python-hook cwd; Hermes has over 170,000 issues and PRs, so a differently worded duplicate may exist.
