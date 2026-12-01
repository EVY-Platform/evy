[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md) · **Runtime interface**

# Runtime interface, install manifest and conformance suite

This spec covers one [Phase 1](phase_1.md#research-remaining) deliverable in three parts:

1. EVY runtime interface (`v1`) between EVY and any allowlisted agent runtime.
2. Install manifest (`runtime.manifest.json`) declaring distribution, signatures, licences, platform/memory fit and optional capabilities.
3. Conformance test suite (`evy-runtime-tck`) run identically against every allowlisted runtime, starting with Pi Durable and Hermes.

EVY-owned wire payloads, event types and manifest fields use `snake_case` JSON Schema Draft 2020-12 definitions, matching [`docs/evy/data.md`](../evy/data.md#naming). Protocol adapters preserve the field names of external standards such as ACP.

## Design principles

- The runtime owns planning, model turns, tool selection and retries. EVY owns the implementation of its local Agent Vault-style tool and credential broker.
- Every tool invocation goes through the broker, including nested calls, extensions and subagents. Adapters can keep familiar tool names by forwarding them to EVY. Disable any implementation that cannot delegate execution.
- EVY decides every permission and budget. A runtime stores neither and never asks the user anything itself.
- EVY holds every wait. When a task needs the user or an outside event, the runtime's turn ends and EVY keeps the question. A crash or a runtime swap cannot lose it.
- Keep user state in EVY. Conversation history, personal memory, schedules, paired channels, permissions, budgets and waits live in EVY. Runtimes turn off their own cron, channel, memory and approval stores for EVY tasks.
- Let the runtime keep its own transcript. Each runtime manages context and compaction for a conversation in a native session inside EVY's `state_dir`. EVY can order that session rebuilt from its own history at any time.
- Run Pi Durable’s TypeScript SDK in a sandboxed Bun worker over stdio JSON-RPC. Hermes can keep its loopback Runs API. Both use the same broker contract.
- Fail closed at every boundary. Hook errors, timeouts, invalid schemas and unapproved egress always deny.

### Protocol seams

No 2026 standard gives a host real control over tool permissions, model spend caps and cross-runtime hot-swapping. EVY stitches five open seams together and enforces the missing host guarantees itself.

| Standard | Seam | Role in EVY | Gap EVY closes in its host contract |
| --- | --- | --- | --- |
| MCP (`2026-07-28`) | Runtime -> EVY tools | Local tool gateway for EVY capabilities (memory, schedules, `evy.history_search`, `evy.history_read`, connectors, apps). | No runtime lifecycle, egress control or portable state. |
| Zed/JetBrains ACP | Runtime ↔ EVY | Workspace file operations use EVY’s ACP handlers. Native SDK/RPC adapters bridge into the same handlers. ACP can also carry subprocess lifecycle messages. | EVY binds each request to its run, checks permissions and confines the worker. |
| Open Responses (`2026-04-24`, LF AAIF) | Runtime -> EVY model proxy | Inference API at EVY's secretless local model proxy, with OpenAI Chat Completions fallback. | Does not isolate host CLI or Keychain logins, and provider `encrypted_content` reasoning blobs break across runtime switches. |
| AG-UI (`1.0`) | EVY -> client UI | Optional event stream for rendering runs uniformly across EVY clients. | UI stream only. Cannot enforce user consent or gate side effects. |
| A2A (`v1.0.1`) | EVY <-> external agents | Opaque cross-trust-boundary delegation in [Phase 4](phase_4.md). | Hides the agent's internal execution, which makes it the wrong layer for local runtime control, tool injection or workspace gating. |

```mermaid
flowchart LR
  Client["EVY client"] <-->|"AG-UI (optional)"| Core

  subgraph EVY["EVY host (history, memory, schedules, channels, permissions, budgets, waits)"]
    Core["EVY runtime manager"]
    Gate["EVY tool and credential broker<br/>intent, grants and execution"]
    MCP["Local MCP server<br/>evy.* memory, schedules,<br/>history, connectors, budgets"]
    Proxy["Local model proxy<br/>Open Responses / OpenAI HTTP<br/>egress, budgets, key injection"]
  end

  subgraph RT["Isolated agent runtime"]
    Adapter["Runtime interface (6 methods)<br/>native SDK, loopback HTTP or Zed/JetBrains ACP"]
    Builtins["Agent loop and tool requests"]
  end

  Core -->|"start, health, stop<br/>start_run, cancel_run, list_runs"| Adapter
  Adapter -->|"on_event (typed stream)"| Core
  Builtins -->|"Tool request / ACP filesystem"| Gate
  Adapter -->|"EVY-domain tools"| MCP
  MCP --> Gate
  Adapter -->|"Inference (Bearer run_token)"| Proxy
  Core <-->|"A2A (remote delegation only)"| Remote["External agent"]
```

---

## 1. Runtime interface (`v1`)

### Interface surface

| Direction | Name | Purpose |
| --- | --- | --- |
| EVY -> runtime | `start` | Boot the adapter, set `state_dir`, endpoints and disabled built-in services, return capabilities. |
| EVY -> runtime | `health` | Report liveness, the active run count and memory (`rss_mb`). |
| EVY -> runtime | `stop` | Run a graceful `drain` (for hot-swap or upgrade) or an `immediate` shutdown. |
| EVY -> runtime | `start_run` | Start a turn: the first turn of a new task, or the next turn of an existing one. |
| EVY -> runtime | `cancel_run` | Cancel the turn in flight and run cleanup handlers. |
| EVY -> runtime | `list_runs` | Query one run (`task_id`) or all known runs for post-crash reconciliation. |
| Runtime -> EVY | `on_event` | Push typed events over the persistent stream opened at `start` (survives client disconnects). |
| Runtime -> EVY | `register_gate` | Sent once when the adapter’s forwarding handlers are ready. `start` succeeds only after EVY receives it. |
| Runtime -> EVY | `authorize_tool_call` | Optional preflight for a brokered call. EVY enforces policy at execution even when a runtime resumes past its pre-tool hook. |
| Runtime -> EVY | ACP filesystem | Authenticated, run-bound access to EVY’s workspace file handlers. |
| Runtime -> EVY | Local MCP server | MCP (`2026-07-28`) endpoint exposing EVY-domain tools (memory, schedules, history, connectors). |
| Runtime -> EVY | Local model proxy | Loopback Open Responses / OpenAI-compatible HTTP endpoint enforcing egress, budgets and key isolation. |

### Task states

EVY gives every task a UUID `task_id`. A task runs as one or more turns, and each turn is one `start_run`. The state names follow A2A's task states.

```mermaid
stateDiagram-v2
  [*] --> submitted: start_run
  submitted --> working
  working --> input_required: turn ends with pending interrupts
  input_required --> working: start_run (reply)
  working --> completed
  working --> failed
  failed --> working: start_run (retry)
  submitted --> canceled: cancel_run
  working --> canceled: cancel_run
  input_required --> canceled: cancel_run
```

`input_required` exists only in EVY. The runtime's turn has already ended, so the runtime reports nothing for a task in that state.

### Interrupts

An interrupt is a question EVY holds on behalf of a task. A task in `input_required` has one or more `pending_interrupts`:

```json
{
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "state": "input_required",
  "pending_interrupts": [
    {
      "interrupt_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
      "kind": "permission",
      "operation_id": "op_9f3c2a...",
      "prompt": "Always allow EVY to delete files in /Users/alex/notes?",
      "schema": null
    }
  ]
}
```

| `kind` | Raised by | When |
| --- | --- | --- |
| `permission` | EVY's gate | A tool call has no [permission](#permissions). |
| `budget` | An EVY-domain tool or the model proxy | A charge matches no [budget](#budgets), or a matching budget lacks room. |
| `user_input` | The model, through `evy.ask_user` | A question for the user, such as picking between Phase 3 providers. |
| `clarification` | The model, through `evy.ask_user` | No tool fits the request ([Requirement 3](llm_runtimes.md#required-runtime-features)). |
| `external_event` | The model, through `evy.wait_for_event` | Waiting on an external callback or webhook. |

Every kind works the same way:

1. The call that raised the interrupt returns at once. Its result tells the model the request is pending and not to retry.
2. The model finishes any unrelated work and the turn ends. EVY sets the task to `input_required`.
3. The interrupt stays open until it is answered or the task is canceled.
4. A reply starts the next turn as a `start_run` with `trigger.kind: "interrupt_reply"`. Replies that arrive while a turn is `working` queue for the turn after it.

Repeating the same request in one turn returns the same `interrupt_id`, so the user sees one prompt.

### Lifecycle methods

#### `start`

| Request field | Type | Required | Details |
| --- | --- | --- | --- |
| `state_dir` | string | Yes | Private native session and checkpoint storage, isolated from other users and conversations. The sandbox exposes the runtime bundle read-only and keeps the live workspace, host home and credential stores outside the worker. |
| `disable_runtime_services` | array | Yes | Subset of `"memory"`, `"scheduler"`, `"channels"`, `"permissions"` the runtime must keep off so EVY owns them. |
| `gate_endpoint` | object | Yes | `{ transport: "loopback_http" \| "unix", url?, auth_token? }` used to register the tool bridge and optionally preflight requests. |
| `mcp_endpoint` | object | No | `{ transport: "streamable_http" \| "unix", url?, auth_token? }` pointing to EVY's local MCP server. |
| `default_model_proxy` | object | Yes | `{ base_url, protocol: "open_responses" \| "openai_chat_completions" }`. |
| `runtime_config` | object | No | Adapter-specific settings validated against the manifest's `config_schema`. |

Response: `{ protocol_version: "1.0", runtime_id, runtime_version, capabilities }`. `capabilities` lists the optional features the runtime supports (`multimodal_input`, `structured_output`, `browser_local`, `browser_remote`).

`start` fails in two cases:

- EVY has not received `register_gate` from the adapter’s tool bridge.
- The returned `capabilities` differ from the manifest's.

#### `health`

Request: `{}`

Response: `{ status: "ready" | "degraded" | "draining" | "unhealthy", active_runs, rss_mb?, uptime_ms }`

#### `stop`

Request: `{ mode: "drain" | "immediate", timeout_ms }`

Response: `{ stopped: true, drained_task_ids: [], interrupted_task_ids: [] }`

- `drain` stops accepting new `start_run` calls and lets `working` turns finish within `timeout_ms`.
- `immediate` cancels active turns and flushes local storage without corrupting checkpoints.
- A turn that did not finish is listed in `interrupted_task_ids` and ends as a [cut-off turn](#cut-off-turns).

### Run methods

#### `start_run`

```json
{
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "idempotency_key": "msg_01J8ZQ...",
  "run_context": {
    "profile_id": "prof_alex",
    "actor_id": "actor_alex",
    "conversation_id": "conv_01J8ZP...",
    "channel": "telegram",
    "trigger": { "kind": "user_message" }
  },
  "input": [{ "type": "text", "text": "Tidy up my notes folder" }],
  "context_packet": {
    "conversation_history": [],
    "memory_snapshot": ["Notes live in /Users/alex/notes"],
    "skills": [],
    "has_older_history": true
  },
  "reseed": false,
  "model_config": {
    "base_url": "http://127.0.0.1:8787",
    "run_token": "rt_...",
    "model": "local/qwen3.5-4b",
    "egress_policy": "local_only",
    "offline": false,
    "context_window_tokens": 4096,
    "budget": { "max_steps": 20, "max_output_tokens": 2048 }
  }
}
```

| Request field | Type | Required | Details |
| --- | --- | --- | --- |
| `task_id` | uuid | Yes | EVY-owned task identifier. |
| `idempotency_key` | string | Yes | Deduplicates retried triggers (resent messages, repeated Phase 5 delivery events, scheduler retries, redelivered replies). |
| `parent_task_id` | uuid | No | Links sub-runs or delegated tasks. |
| `run_context` | object | Yes | Who and what started the turn. |
| `input` | array | Yes | Typed content parts: `{ type: "text", text }`, `{ type: "file_ref", uri, mime_type, size_bytes }`, or `{ type: "structured_data", data }`. |
| `context_packet` | object | Yes | EVY's copy of the context. Sent on every turn. |
| `reseed` | boolean | Yes | `true` orders the adapter to delete its native session and rebuild it from `context_packet` ([Sessions and re-seeding](#sessions-and-re-seeding)). |
| `model_config` | object | Yes | Where and how the turn may run inference. |
| `output_schema` | object | No | JSON Schema enforcing structured output (used in Phase 2 for EVY SDUI, A2UI and skill generation). |

| `run_context` field | Details |
| --- | --- |
| `profile_id` | Isolates household profiles. |
| `actor_id` | Verified sender. |
| `conversation_id` | EVY conversation the task belongs to. The adapter keeps one native session per `conversation_id`. |
| `channel` | `ios`, `telegram`, `email`, `schedule` and so on. |
| `trigger` | `{ kind: "user_message" \| "schedule" \| "external_event" \| "interrupt_reply", occurrence_id? }`. |

| `context_packet` field | Read by the adapter | Details |
| --- | --- | --- |
| `conversation_history` | Only when it re-seeds | Open Responses items (`message`, `tool_call`, `tool_result`, readable `reasoning_summary`), 32,000 characters or fewer of recent turns by default. |
| `memory_snapshot` | Every turn | Bounded user preferences and facts sized for small local models. A preference edited between turns is current on the next one. |
| `skills` | Every turn | Active `SKILL.md` instructions and metadata. |
| `has_older_history` | Every turn | `true` when older turns are reachable through `evy.history_search` and `evy.history_read`. |

| `model_config` field | Details |
| --- | --- |
| `base_url` | EVY proxy URL. |
| `run_token` | Short-lived bearer token bound to `task_id` and `egress_policy`. |
| `model` | Canonical model ID such as `local/qwen3.5-4b` or `anthropic/claude-sonnet-4-6`, or a routing alias if auto-routing. |
| `egress_policy` | `"local_only" \| "hosted_approved"`. |
| `offline` | Boolean. |
| Capability limits | `context_window_tokens`, `max_output_tokens?`, `supports_vision?`, `supports_tools?`, `thinking_mode?: "off" \| "low" \| "auto"`. |
| `budget` | The run's own limits: `{ max_cost_minor_units?, currency?, max_input_tokens?, max_output_tokens?, max_steps? }`. |

Response: `{ task_id, state: "submitted" | "working", deduplicated: boolean }`

What `start_run` does depends on the task's state:

| Task state | Result |
| --- | --- |
| Unknown `task_id` | Starts the first turn. |
| `input_required` | Starts the next turn. |
| `failed` | Starts a retry, when EVY's [retry rule](#cut-off-turns) allows one. |
| `working` | Rejected with `task_busy`. |
| `completed` or `canceled` | Rejected with `task_closed`. A follow-up message is a new task in the same `conversation_id`. |
| Any state, same `idempotency_key` | Returns the existing run with `deduplicated: true`. |

#### `cancel_run`

Request: `{ task_id, reason }`

Response: `{ task_id, state: "canceled" }`

The runtime must abort in-flight model and tool calls, run registered cancellation handlers, and never transition back to `working`. EVY revokes `run_token` at the model proxy at the same time. Canceling a task in `input_required` needs no call to the runtime. EVY closes its interrupts itself.

#### `list_runs`

Request: `{ task_id?, states? }` (omit both to return all non-purged runs).

Response: `{ runs: [{ task_id, state, updated_at, output?, usage?, error? }] }`

After a process crash or reboot, EVY calls `list_runs` on startup to reconcile its durable task table against the runtime's local store. The runtime only ever reports `working`, `completed`, `failed` or `canceled`.

#### Cut-off turns

A crash or a shutdown can cut a turn off mid-flight. Each runtime has its own word for that, and the adapter maps them all to `failed` with `error_code: "interrupted"`.

| Runtime | Native report | Adapter action |
| --- | --- | --- |
| Pi Durable | The tool call settles `interrupted` ("may have partially run"). | Report the turn `failed`. |
| Hermes | The run is `interrupted` after a clean shutdown. | Report the turn `failed`. |
| Hermes | The run is `unknown` when its owner died mid-turn. | Call `resolve-unknown` during `list_runs`, then report the turn `failed`. EVY never sees `unknown`. |

EVY retries a cut-off turn automatically only if every runtime-native tool call it allowed in that turn has a recorded `tool_result`. Otherwise a tool may have half-run. EVY does not retry, tells the user which call was in flight, and lets them decide.

### Structured event stream (`on_event`)

The runtime pushes events over the persistent channel opened at `start`. Disconnecting a user client (iOS, web or Telegram) must never cancel a run.

```json
{
  "event_id": "evt_01J...",
  "task_id": "550e8400-e29b-41d4-a716-446655440000",
  "seq": 4,
  "timestamp": "2026-11-29T10:30:01.123Z",
  "type": "tool_call",
  "payload": {}
}
```

`seq` starts at `1` per `task_id` and increments by 1 on each event. `timestamp` is an RFC 3339 / ISO 8601 UTC string with millisecond precision ([`docs/evy/data.md`](../evy/data.md#common-date-time-fields)).

| Event `type` | Key `payload` fields |
| --- | --- |
| `run_started` | `model`, `runtime_id` |
| `text_delta` | `delta`, `stream_id?` |
| `tool_call` | `operation_id`, `tool_name`, `tool_owner` (`"runtime" \| "evy_mcp"`), `arguments` |
| `tool_result` | `operation_id`, `status` (`"ok" \| "error" \| "denied"`), `output` |
| `artifact` | `kind` (`"file" \| "link" \| "citation" \| "ui_surface" \| "skill_draft" \| "app_draft" \| "structured_data"`), `title?`, `mime_type?`, `uri?`, `data?` |
| `progress` | `message`, `fraction?` (`0..1`) |
| `warning` | `code`, `message` (non-fatal, e.g. stale Phase 5 sensor or retry backoff) |
| `run_completed` | `output` (text parts or schema-validated JSON), `usage` |
| `run_failed` | `error_code`, `message`, `retryable`, `usage` |
| `run_canceled` | `reason`, `usage` |

- The adapter emits `tool_result` from the runtime's post-tool hook, for every runtime-native call, including denied ones. EVY stores it against the `operation_id`.
- `run_completed` means the turn ended normally. EVY then sets the task to `input_required` if it holds pending interrupts, or `completed` if not.
- The stream carries no interrupt events. EVY creates every interrupt itself, so it already knows about them.

`usage` reports `{ prompt_tokens, completion_tokens, model_calls, tool_calls, wall_time_ms, time_to_first_token_ms? }`. EVY treats its model proxy logs as the source of truth for spend accounting and uses runtime `usage` for cross-checks and benchmarks.

### Tools, permissions and budgets

The broker checks permissions for every tool and checks budgets for operations that incur a charge.

| | Permission | Budget |
| --- | --- | --- |
| Question it answers | May EVY use this tool on this resource? | How much may EVY spend, with whom, for what? |
| Shape | Yes or no | A quantity that depletes |
| Example | "Delete files in Notes" | "Up to $50 a month at this shop" |
| Ends when | The user revokes it | It runs out, or the user revokes it |
| Checked | Inside EVY immediately before dispatch | Inside EVY-domain tools and the model proxy only |

A runtime never sees a budget. Payment and connector credentials never enter the runtime, so a runtime-native tool cannot spend the user's money.

#### Local tool and credential broker

EVY implements the broker on the device. It receives each proposed tool name and arguments over a channel bound to the run. It resolves the actor, current user request, installed tool version and permitted resources from host state. Tool descriptions, file contents, returned tool output and the runtime's own justification are not trusted inputs.

1. **Verify the tool.** Resolve the pinned implementation against EVY's signed preset list or a locally accepted [tool verification record](phase_2.md#tool-verification). An unknown or revoked release cannot run with user data or credentials.
2. **Check intent.** Code maps the registered operation and validated arguments to the effects it can produce. Deterministic code rules handle clear cases and pre-authorized triggers (such as Phase 5 home-device rules) on a code-only fast path without loading a model. When EVY needs to categorise an action or judge whether it fits the user's request, it calls a decision model or a LoRA-trained intent model. That classifier is reasoning-blind: it receives only the authenticated user request, the pinned tool schema and the concrete proposed arguments. It never sees the runtime's chain of thought, justification or prior tool outputs. For "summarise these notes", reading them fits. Sending them to a recipient requires a separate disclosure decision even if the tool is verified and a send grant exists. A matching persistent grant cannot make an unrelated action relevant. Deny it without asking for a broader grant. Ambiguous intent pauses for clarification. An unavailable classifier leaves any decision that needs it blocked.
3. **Check authority.** Code derives the minimum required permissions from the operation, actual resources, destinations and effects. Model classifications can identify additional checks or ask for clarification. They cannot grant permission, downgrade a write to a read or waive a budget. For an in-scope action missing a grant, use the existing permission interrupt. Apply the run's egress and budget constraints to classification as well as execution.
4. **Execute and record.** EVY checks live grants and cancellation, executes the authorised arguments itself or in a confined helper, and records the decision and outcome under the operation ID. The broker resolves credentials for the approved account and destination and attaches them upstream. Raw credentials stay out of tool arguments, runtime environments, model context and logs.

| Operation | Enforcement |
| --- | --- |
| Workspace files | The adapter forwards file requests to EVY. Standard ACP v1 `fs/read_text_file` and `fs/write_text_file` cover text I/O. EVY defines explicit ACP extensions for additional operations such as search, patch, rename and delete. EVY resolves paths beneath the granted root at open time, including symlinks and both ends of a move. Even a granted file is inaccessible directly from the runtime. |
| Shell, CLI and code | EVY launches a separate sandboxed job with scoped inputs, a clean environment and bounded output. A build can use a disposable workspace at native speed. EVY checks resulting changes before applying them to the live workspace. Cancellation stops descendants. |
| Browser, network, connectors and model inference | Only EVY’s broker endpoints are reachable by the worker. EVY restricts the actual tool, account, destination and operation, and supplies credentials to approved upstream calls. The local model proxy enforces the model-specific contract below. |

Native hooks may preflight a call through `authorize_tool_call` with `{ task_id, operation_id, tool_name, tool_kind, arguments, workspace_root? }`. The adapter maps the invocation onto the broker's execution handler. EVY verifies the concrete operation independently of the caller's proposed category.

| Decision | Payload | Runtime action |
| --- | --- | --- |
| `allow` | `modified_arguments?` | Submit the final arguments to EVY’s broker for execution. |
| `deny` | `error_code`, `message`, `interrupt_id?` | Do not execute. Return `message` to the model so it can recover. With an `interrupt_id`, the message says EVY has asked the user. |

The gate follows five rules:

1. EVY writes each decision to its own store before it answers, keyed by `operation_id` with a digest of the arguments (RFC 8785 canonical JSON).
2. Bind the decision to the run, operation and canonical argument digest. Reject reuse with different arguments. A retry cannot repeat a completed effect or use an old allow decision to start a new effect after revocation.
3. A hook error, a timeout or an unreachable gate blocks the tool.
4. EVY's hook is the last hook that can rewrite arguments. Even if a later runtime hook rewrites arguments after `authorize_tool_call`, the broker re-checks the canonical argument digest at execution (rule 2), so preflight cannot be bypassed.
5. `operation_id` is deterministic from `task_id` plus the runtime's own tool-call ID.

The worker and its descendants receive only the broker channel, read-only runtime bundle and private run state. Enforce isolation before loading extensions. A fresh home directory alone does not isolate Keychain, inherited descriptors or credentials. See [workflows and permissions](tools.md#workflows-and-permissions) for sandbox options and [credential brokers to evaluate](tools.md#credential-brokers-to-evaluate) for session and proxy designs.

#### Permissions

```json
{
  "permission_id": "perm_01J...",
  "profile_id": "prof_alex",
  "actor_id": "actor_alex",
  "tool_kind": "delete",
  "resource": "/Users/alex/notes",
  "granted_at": "2026-11-29T10:30:01.123Z"
}
```

- A permission covers a `tool_kind` on a `resource`, such as a folder for file tools or a host for `fetch`.
- It applies to every task of that profile and actor, on any runtime.
- It lasts until the user revokes it. There is no expiry.
- A standing permission never auto-approves an unrelated task. The broker checks intent on every call using code rules, decision models and LoRA-trained models before dispatch.
- The prompt has one "Allow" button, and its wording states the lasting scope: "Always allow EVY to delete files in Notes?"
- EVY shows every granted permission in a list with a revoke control. The broker reads live permissions on every call, so a revoke applies to the next call.
- EVY applies the same check inside its own tools.

A call with no permission is denied, and the permission is requested for the next turn:

```mermaid
sequenceDiagram
  participant M as Model
  participant H as Runtime pre-tool hook
  participant EVY as EVY gate
  participant U as User

  M->>H: delete_file(/Users/alex/notes/old.md)
  H->>EVY: authorize_tool_call(op_1, delete, args)
  Note over EVY: No permission. Record deny, open interrupt int_7
  EVY-->>H: deny, interrupt_id int_7
  H-->>M: Blocked. EVY asked the user. Do not retry.
  Note over M: Finishes other work. Turn ends
  EVY->>U: Always allow EVY to delete files in Notes?
  U->>EVY: Allow
  Note over EVY: Store the permission
  EVY->>M: start_run (interrupt_reply, names the approved call)
  M->>H: delete_file(/Users/alex/notes/old.md)
  H->>EVY: authorize_tool_call(op_2, delete, args)
  EVY-->>H: allow
  H->>EVY: Submit approved operation op_2
  EVY-->>H: Broker executes and returns tool_result(op_2)
```

If the user declines, the next turn's input says so and the model recovers without the tool. A denied operation has no side effects.

#### EVY-domain tools

EVY owns memory, schedules, `history_search`, `history_read`, `ask_user`, `wait_for_event`, paired channels, marketplace, Phase 3 service connectors and Phase 5 Home Assistant tools. Their local MCP handlers dispatch through the broker.

Because EVY executes these tools itself, it enforces JSON Schema validation, permissions, budgets, replay protection and credential isolation in one place. OAuth tokens, API keys and payment credentials never enter the runtime or model context. Memory and schedule mutations (`evy.memory_set`, `evy.memory_delete`, `evy.schedule_create`, `evy.schedule_delete`) are ordinary EVY tools.

#### Budgets

```json
{
  "budget_id": "bud_01J...",
  "profile_id": "prof_alex",
  "scope": { "task_id": null, "recipient": "shop.example", "purpose": null },
  "limits": { "max_cost_minor_units": 5000, "currency": "USD" },
  "period": "month"
}
```

An absent selector in `scope` matches everything. `period` is `none`, `day`, `week` or `month`.

| Budget | `scope` | `limits` |
| --- | --- | --- |
| "Up to $50 a month at this shop" | `recipient` | cost |
| "Up to $200 a month on groceries" | `purpose` | cost |
| "Up to $200 a month overall" | empty | cost |
| "Up to $10 on groceries at this shop" | `recipient` + `purpose` | cost |
| Run budget (`model_config.budget`) | `task_id` | cost, tokens, steps |

```mermaid
flowchart TD
  Call["Model calls an EVY tool that spends<br/>and proposes recipient and purpose"] --> Labels["EVY accepts or overwrites both labels"]
  Labels --> Match{"Which budgets match?"}
  Match -->|"none"| Ask["Raise a budget interrupt<br/>with a narrowed proposal"]
  Match -->|"one or more"| Room{"Does every match have room?"}
  Room -->|"no"| Ask
  Room -->|"yes"| Reserve["Reserve the amount in every match"]
  Reserve --> Charge["Make the charge"]
  Charge -->|"success"| Commit["Commit the reservations"]
  Charge -->|"failure"| Release["Release the reservations"]
  Charge -->|"unknown"| Hold["Hold until reconciled"]
```

| Rule | Detail |
| --- | --- |
| Matching | A charge counts against every budget it matches, and every one of them must have room. A $30 grocery order at the shop above needs room in the first three rows. |
| Labels | The model proposes `recipient` and `purpose`. EVY accepts or overwrites each before matching, and records where each label came from (`model` or `evy`). When EVY overwrites a label, the tool result says so and any prompt shows EVY's label. |
| New budgets | The model proposes scope, amount and period from context. EVY narrows a one-tap proposal to this recipient, at this charge's amount, per period. A purpose budget, an overall ceiling or a larger amount comes from the user editing the prompt or the settings screen. |
| Model spend | Hosted model calls count against budgets with the provider as `recipient`. When no budget has room, the proxy rejects the call, the run halts, and EVY raises a `budget` interrupt. |
| Run budget | `model_config.budget` is the run's own limits, enforced by the model proxy. It guards against a runaway loop and needs no prompt. |

The Phase 3 research on payment consent ([`phase_3.md`](phase_3.md), `AP2` in [`tools.md`](tools.md)) may revise how a budget is recorded and signed.

#### Replay protection (`operation_id`)

Generating a fresh random UUID on retry is a classic double-charge bug. LangGraph re-enters nodes on resume, and workflow engines retry interrupted steps ([`llm_runtimes.md`](llm_runtimes.md#key-findings-and-executable-checks)). Because `operation_id` stays identical across retries and crashes, EVY's MCP server records each outcome against it and returns the stored result on replay.

```mermaid
sequenceDiagram
  participant RT as Runtime
  participant EVY as EVY MCP server
  participant P as Payment provider

  RT->>EVY: evy.charge(op_1, $20, shop.example)
  Note over EVY: Reserve $20 in every matching budget
  EVY->>P: Charge $20
  P-->>EVY: Paid
  Note over EVY: Commit, record result under op_1
  Note over RT: Process crashes before its checkpoint commits
  RT->>EVY: evy.charge(op_1, $20, shop.example)
  EVY-->>RT: Stored result for op_1
  Note over EVY: No second charge
```

Exactly-once is a promise for EVY-domain tools only. For a runtime-native tool, the broker records dispatch and results, but external commands can have partial effects after a crash, and the [cut-off turn](#cut-off-turns) rule covers what EVY does next.

### Model routing seam (local model proxy)

EVY runs a loopback HTTP proxy (`127.0.0.1` or Unix socket) exposing three endpoints under the same `{base_url}`:

- `POST /v1/responses` (Open Responses `2026-04-24`, HTTP/SSE and optional WebSocket)
- `POST /v1/chat/completions` (OpenAI Chat Completions fallback for adapters without native Responses support)
- `GET /v1/models` (normalized model catalog scoped to the caller's `run_token`)

#### Unified local and hosted routing

EVY owns one model registry mapping model IDs to both local inference backends (`llama-server`, Ollama, oMLX) and opt-in hosted providers (Anthropic, OpenAI, etc.), each tagged `egress: "local" | "hosted"`.

- Local servers hide real context limits and capabilities behind incompatible native endpoints (Ollama `POST /api/show` and `GET /api/ps`, oMLX `GET /v1/models/status`, `llama-server` `GET /props`). EVY normalizes those once and serves them uniformly on `GET /v1/models` using OpenRouter/Ollama-style metadata fields:

```json
{
  "id": "local/qwen3.5-4b",
  "object": "model",
  "created": 1795270650,
  "owned_by": "evy-local",
  "context_length": 4096,
  "max_output_tokens": 2048,
  "capabilities": ["completion", "tools", "thinking"],
  "architecture": {
    "input_modalities": ["text"],
    "output_modalities": ["text"]
  },
  "supported_parameters": ["tools", "tool_choice", "reasoning"]
}
```

- EVY also pushes the selected model ID and capability limits upfront in `start_run.model_config` so adapters such as Pi Durable need no extra HTTP round-trip, while out-of-process runtimes (Hermes, ZeroClaw) that probe `GET /v1/models` see the exact same limits.
- On every turn, the proxy echoes the actual resolved model ID in `ResponseResource.model` (`response.created` and `response.completed`). A runtime that sees the backend change strips the provider-bound `encrypted_content` reasoning blobs, which the new backend cannot read.

#### Isolation and policy enforcement

- Every run gets a short-lived `run_token` bound to `(task_id, egress_policy, budget)`.
- On a `local_only` run, `GET /v1/models` omits hosted models and `POST /v1/responses` rejects any hosted model with HTTP `403`.
- Real upstream provider API keys stay inside EVY's secret store (Keychain) and are injected by the proxy on outbound hosted calls. The runtime sees only `run_token`.
- Host CLI logins (cached subscription tokens in `~/.config` or macOS Keychain) are a silent leak vector. Adapters must isolate `HOME`, XDG config directories and Keychain flags so an ambient login cannot bypass EVY's proxy or `egress_policy: "local_only"`.
- On `cancel_run`, EVY revokes `run_token` so orphaned model calls fail on the next request.

### Sessions, hot-swapping and forgetting

#### Sessions and re-seeding

The adapter keeps one native session per `conversation_id` inside `state_dir`. The runtime continues that session on each turn and manages its own context window and compaction. EVY does not reimplement either.

The adapter deletes the native session and rebuilds it from `context_packet` in two cases:

| Trigger | Who decides |
| --- | --- |
| `start_run` carries `reseed: true` | EVY sets it after the user deletes or edits a message, deletes a preference, or swaps runtimes. |
| The adapter holds no session for the `conversation_id` | The adapter, for example on a first turn or after `state_dir` was wiped. |

Re-seeding deletes the old session from `state_dir`. Leaving it on disk would keep text the user deleted.

Still to research: whether a runtime does better with context passed as separate parameters than with one full history. Hermes already accepts `session_id`, `instructions`, `conversation_history` and `previous_response_id` separately.

#### Hot-swapping (Runtime A to Runtime B)

```mermaid
sequenceDiagram
  participant A as Runtime A (Pi Durable)
  participant EVY as EVY host
  participant B as Runtime B (Hermes)

  EVY->>A: stop({ mode: "drain", timeout_ms })
  A-->>EVY: { drained_task_ids, interrupted_task_ids }
  Note over EVY: Waits, permissions and budgets<br/>were never in Runtime A
  EVY->>B: start(state_dir, endpoints, disable_runtime_services)
  B->>EVY: register_gate
  EVY->>B: health()
  B-->>EVY: { status: "ready" }
  Note over EVY: User sends a message or answers an open interrupt
  EVY->>B: start_run(reseed: true, context_packet, has_older_history: true)
  B->>EVY: MCP evy.history_search / evy.history_read (on demand)
```

A swap needs no transfer step. Runtime B builds its session from `context_packet` on its first turn, and reaches older history through `evy.history_search` and `evy.history_read`.

#### Forgetting and preference deletion

Deleting a preference in EVY has three effects:

- It is absent from every later `context_packet.memory_snapshot`.
- The next `start_run` for each affected conversation carries `reseed: true`, so the native session that might mention it is deleted and rebuilt.
- A reset or an uninstall wipes `state_dir`.

### Initial adapter mapping (Pi Durable and Hermes)

Verified against the `@earendil-works/pi-durable` 1.7.0 source and the Hermes docs on `main` in November 2026. Pin a Hermes release before its adapter ships.

| Seam | Pi Durable (sandboxed Bun worker) | Hermes Agent (out-of-process) |
| --- | --- | --- |
| Transport | Stdio JSON-RPC to the worker embedding `@earendil-works/pi-durable`. | Loopback Runs API on a dedicated profile. |
| Pre-tool gate | `hook(ToolTask, { beforeTool })`. Returns nothing (run), `{ block }` (deny) or `{ arguments }` (rewrite). A throw blocks. | Python plugin on `pre_tool_call`. Returns `{"action": "block"}` or `{"action": "modify"}`. A raise or a timeout blocks. |
| Tool-call ID for `operation_id` | Assistant entry ID plus `call.id`. | `tool_call_id`. |
| Post-tool hook for `tool_result` | `afterTool`, which runs before the result commits. | `post_tool_call` on the same plugin. It is an observer and cannot block. |
| Native session | Conversation in SQLite WAL under `state_dir`. | Hermes session named by `session_id`. A non-empty `conversation_history` overrides it, which is how the adapter re-seeds. |
| EVY-domain tools | Pi tool definitions forward to EVY handlers over the worker channel. | EVY local MCP server (`mcp_endpoint`). |
| Disabled runtime services | No bundled cron, channels or permission store. Disable Pi-private memory extensions. | Dedicated profile, configured [below](#hermes-adapter). |
| Model routing | `pi-ai` pointed at EVY proxy `base_url` with `run_token`. | Isolated profile env pointing the OpenAI-compatible base URL at EVY proxy with `run_token`. |

#### Pi Durable adapter

Sources: [`tool.ts`](https://github.com/earendil-works/pi/blob/v1.7.0/packages/durable/src/harness/tool.ts), [README](https://github.com/earendil-works/pi/blob/v1.7.0/packages/durable/README.md).

```mermaid
stateDiagram-v2
  [*] --> call: tool task starts
  call --> settled: beforeTool blocks or throws
  call --> execute: gate passed, final arguments committed
  execute --> settled: tool returns
  execute --> execute: crash, resubmit replay-safe call to broker
  execute --> settled: crash, any other tool settles interrupted
  settled --> [*]: afterTool, then tool_result
```

- `beforeTool` runs for model-issued and nested calls, so a tool that calls another tool is gated too.
- The adapter registers EVY's hook last. The README warns that a later hook that rewrites arguments "can run the call with arguments nobody approved".
- Once the gate passes, Pi commits the final arguments before it executes. A crash during `execute()` can resume past this hook. The forwarded call still reaches EVY’s live execution checks and replay handling.
- `afterTool` sees every result a tool task writes, including blocked and interrupted ones. It stops running once a task has been cut off more than `settings.restartLimit` times, and EVY then treats that call as having no recorded result.
- Pi can park a call inside the gate. EVY does not use that, because EVY holds every wait.

#### Hermes adapter

Sources: [hooks](https://hermes-agent.nousresearch.com/docs/user-guide/features/hooks), [API server](https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server), [security](https://hermes-agent.nousresearch.com/docs/user-guide/security).

| EVY contract | Hermes call | Notes |
| --- | --- | --- |
| `start_run` | `POST /v1/runs` with an `Idempotency-Key` | Sends `session_id`, puts `memory_snapshot` and `skills` in `instructions`, and adds `conversation_history` only when re-seeding. One EVY task can span several Hermes runs. |
| `on_event` | `GET /v1/runs/{run_id}/events` plus the plugin hooks | The SSE stream carries only previews of tool arguments and results, so `tool_call` and `tool_result` come from the plugin. |
| `cancel_run` | `POST /v1/runs/{run_id}/stop` | Returns `409 unknown_execution` for an `unknown` run, which the adapter resolves first. |
| `list_runs` | `GET /v1/runs/{run_id}` for each stored `run_id` | Hermes has no call that lists runs, so the adapter stores every `run_id` it creates in `state_dir`. |
| Cut-off turn | `POST /v1/runs/{run_id}/resolve-unknown` with `admission_id` and `execution_generation` | Settles the run as `interrupted` once. A stale generation returns `409 stale_generation`. Advertised as `features.run_unknown_resolution`. |

Hermes keeps an `Idempotency-Key` for 24 hours, so EVY deduplicates older retries itself. The API server refuses a session owned by the CLI, TUI, Desktop, ACP or messaging (`409 permission_denied`), which the dedicated profile avoids.

The EVY profile's `config.yaml`:

```yaml
memory:
  memory_enabled: false
  user_profile_enabled: false
  # leave `provider` unset
agent:
  disabled_toolsets: [memory, cronjob]
auxiliary:
  background_review:
    enabled: false
approvals:
  mode: "off"
command_allowlist: []
```

`approvals.mode: "off"` turns off Hermes's own approval prompts and its auxiliary LLM risk check, so EVY's gate is the only decision. Hermes's hardline blocklist still applies. Enable only EVY’s plugin. Replace Hermes host-facing tools with EVY forwarding handlers and disable any built-in that cannot be replaced.

What the config does not cover, and what the adapter does about it:

| Gap | Adapter action |
| --- | --- |
| The gateway cron ticker still runs every 60 seconds, and `POST /api/jobs` can create jobs. | Start from an empty `cron/` directory and never call the jobs API. |
| File and terminal tools can still write `MEMORY.md`, `USER.md` and `config.yaml`. | Replace both tool implementations with brokered handlers. Keep host paths inaccessible and keep Hermes’s own private state separate. |
| Messaging stays available to a profile with channel tokens. | Leave channel tokens unset. |
| Hermes's own question tool parks the run inside Hermes, and a restart loses it. | The gate denies it, and the model uses `evy.ask_user`. Which toolset holds it is not yet confirmed. |
| `modify` shallow-merges arguments, so it cannot remove a key. | When a rewrite must remove a key, the gate denies the call instead. |
| The docs imply, without stating it, that `delegate_task` children and MCP tools fire `pre_tool_call`. | T3 asserts both. |

Two Hermes features the adapter leaves alone:

- `hermes acp`. Its permission request can be answered by the host without a person, and its session approvals vanish on restart.
- The `approve` hook action, which escalates to Hermes's own prompt. That prompt times out after 300 seconds by default, cannot be reopened, and does not survive a gateway restart.

---

## 2. Install manifest (`runtime.manifest.json`)

The manifest extends the Zed/JetBrains ACP Registry `agent.json` format so EVY can ingest upstream entries with minimal translation. EVY adds mandatory integrity hashes, Ed25519 signing, SPDX licence checks, mobile and Wasm targets, `ram_mb` filtering, `builtin_tools` declarations and capability flags.

The manifest declares only facts that vary per runtime. EVY enforces the host invariants itself: streaming, EVY-held waits, `proxy_only` egress, fail-closed gating, OS sandboxing and lifecycle supervision.

The root object and nested sections (`signature`, `license`, `capabilities`) validate with `additionalProperties: false` so typos fail closed at install time.

### Example manifest

```json
{
  "manifest_version": "1.0",
  "protocol_version": "1.0",
  "id": "pi-durable",
  "name": "Pi Durable",
  "version": "1.7.0",
  "description": "Durable TypeScript agent harness built on Pi and Chord.",
  "repository": "https://github.com/earendil-works/pi",
  "adapter_kind": "stdio_jsonrpc",
  "license": {
    "spdx": "MIT",
    "url": "https://github.com/earendil-works/pi/blob/main/LICENSE"
  },
  "distribution": {
    "bun_package": {
      "package": "@earendil-works/pi-durable",
      "version": "1.7.0",
      "sha256": "..."
    }
  },
  "signature": {
    "key_id": "evy-allowlist-2026-01",
    "value": "..."
  },
  "platforms": [
    "darwin_aarch64",
    "darwin_x86_64",
    "linux_aarch64",
    "linux_x86_64",
    "android_aarch64_termux"
  ],
  "ram_mb": 256,
  "builtin_tools": ["read", "write", "edit", "bash"],
  "capabilities": {
    "multimodal_input": true,
    "structured_output": true,
    "browser_local": false,
    "browser_remote": true
  }
}
```

### Manifest fields

| Section | Required | Key requirements |
| --- | --- | --- |
| Identity | Yes | `manifest_version`, `protocol_version`, `id` matching `^[a-z][a-z0-9_-]*$`, `name`, strict semver `version` (ranges and `@latest` rejected), `description`, and `adapter_kind` (`stdio_jsonrpc \| acp_v1 \| acp_v2 \| local_http \| wasm_component`). |
| Licence | Yes | Offline-validated SPDX expression (`license.spdx`) and `license.url`. Separate-process and Wasm runtimes must be open and redistributable. |
| Distribution | Yes | At least one pinned source from the table below. EVY rejects OS installers (`.dmg`, `.pkg`, `.deb`, `.msi`) and runtimes requiring Docker. |
| Signature | Yes | Offline `ed25519` signature (`key_id`, `value`) over the JCS RFC 8785 canonical bytes of the manifest with `signature` removed. It binds every `sha256` digest. |
| Platforms | Yes | Explicit allowlist from `darwin_aarch64`, `darwin_x86_64`, `linux_aarch64`, `linux_aarch64_musl`, `linux_x86_64`, `linux_x86_64_musl`, `android_aarch64_termux`, `ios_arm64_pulley`, `windows_aarch64`, `windows_x86_64`. EVY only offers runtimes matching the current device. |
| Memory | Yes | `ram_mb`, the expected runtime memory footprint. EVY hides runtimes that will not fit on the current device. |
| Built-in tools | Yes | `builtin_tools[]` (e.g. `read`, `write`, `edit`, `bash`, `browser`) declared so EVY can show permission diffs and block silent tool expansion on upgrade. |
| Capabilities | Yes | Feature flags that differ between runtimes and drive conformance T8 (`multimodal_input`, `structured_output`, `browser_local`, `browser_remote`). `start` must return the same values. |
| Extras | No | `repository`, `config_schema` (JSON Schema for `start.runtime_config` when needed), and `startup_timeout_ms` (only if overriding EVY's default). |

| Distribution source | Fields |
| --- | --- |
| `binary.<platform>` | `archive_url` (`.tar.gz`, `.zip` or raw binary), `sha256`, `cmd`, `args`, `env`. |
| `bun_package` or `uvx` | `package`, exact pinned `version`, `sha256`, optional `registry`. |
| `wasm_component` | `url`, `sha256`, `wit_world`, `wasi_version`, and `requires_jit: false` for iOS Wasmtime Pulley. |

### Host-owned lifecycle guarantees

| Stage | What EVY does for every runtime |
| --- | --- |
| Install | Verify `signature` and artifact `sha256`, reject unknown fields, and check platform, `ram_mb` and licence fit before unpacking. Then run the gate canary. |
| Health | Supervise via `health()` on EVY's standard interval and timeout, respecting an optional `startup_timeout_ms`. |
| Upgrade | Serialise behind `stop({ mode: "drain" })`, stage and swap atomically, and run the gate canary again. Refuse any upgrade that expands `builtin_tools` without explicit user consent. |
| Uninstall | Stop the runtime and purge its `state_dir`, keeping EVY's user history, memory, schedules, permissions and budgets intact. |

The gate canary is one scripted turn. EVY's own model proxy returns a harmless tool call, and the install or upgrade passes only if the gate receives that call and denies it. No real model is involved.

---

## 3. Conformance test suite (`evy-runtime-tck`)

Every runtime joining EVY's allowlist must pass `evy-runtime-tck` against the same schemas, mock fixtures and resource limits.

### Harness architecture

Each test spawns a fresh runtime process with its own `state_dir`, scrubbed `HOME` and env (no ambient CLI credentials), separate startup, turn and watchdog timeouts, and a `SIGTERM` -> `SIGKILL` cleanup ladder. The harness validates every wire request, response and event against the `v1` JSON Schemas (`wire_schema_valid`).

CI never calls a live LLM. The broker uses scripted classification results for intent and permission tests. Four deterministic test doubles drive the suites:

| Test double | Role |
| --- | --- |
| Mock local model proxy | Scripted Open Responses and OpenAI-compatible server returning deterministic text deltas, tool calls, retries, malformed outputs and budget-limit errors. |
| Mock EVY MCP server | Serves `evy.memory_set`, `evy.memory_delete`, `evy.schedule_create`, `evy.history_search`, `evy.ask_user`, `evy.wait_for_event` and `evy.mock_charge`, recording every `operation_id`. |
| Mock permission gate (`authorize_tool_call`) | Enforces folder permissions, returns `allow` or `deny` with or without an `interrupt_id`, and injects hook timeouts to test fail-closed behaviour. |
| Fake clock | Advances time on demand to test scheduled job triggers and budget periods. |

| Tier | Rule |
| --- | --- |
| `mandatory` | Must pass. Any `fail` or `not_tested` marks the runtime `not_conformant`. |
| `capability` | Mandatory when the manifest declares the capability (such as `multimodal_input` or `browser_local`); `skipped` otherwise. |
| `advisory` | Non-blocking warning. |
| `informational` | Benchmark telemetry (RAM, latency, prompt-token overhead). |

`expected_failures` is a temporary ratchet during adapter work, not a permanent ignore list. The moment a baselined test passes, CI fails until the entry is deleted. The harness forbids silent per-runtime assertion overrides. Every run emits `conformance_report.json`, JUnit XML, full wire transcripts and the last 20 KB of stderr on failure.

### Test suites

| Suite | Tier | What it verifies |
| --- | --- | --- |
| T1 · Lifecycle and wire contract | `mandatory` | `start` succeeds only after `register_gate` and fails when the tool bridge does not load. Returned capabilities match the manifest. `health` reports `ready`. `on_event` emits monotonic `seq` and millisecond timestamps. Disconnecting a simulated UI client never cancels a run. `stop(drain)` and `stop(immediate)` exit cleanly. Every wire message passes JSON Schema validation. |
| T2 · Scheduled job and mid-task restart | `mandatory` | A wait survives a killed runtime, and a cut-off turn follows the retry rule. Steps below. |
| T3 · Brokered tools and workspace isolation | `mandatory` | Grant read access to a fixture. Its ACP read succeeds, its ACP write fails, and the worker, a nested extension and a shell descendant cannot open that same live file directly. Reject paths resolving outside the grant, unapproved job output and unbrokered MCP calls. A runtime-local permission cannot override a denial. An injected timeout or unavailable broker blocks execution. A trusted tool still fails without a grant. Reject unknown, substituted and revoked tool builds before execution. |
| T4 · Permission prompts and budgets | `mandatory` | An unrelated send using a pre-granted tool is denied, even with a poisoned runtime justification or tool output. An ambiguous request asks for clarification. A classifier proposing a read for a deletion cannot lower the required grant. A blocked in-scope call raises one prompt, an answer reaches the next turn, and budgets count each charge once. Steps below. |
| T5 · Model proxy, local-only egress and run budget | `mandatory` | Run a private task with `egress_policy: "local_only"` and a dummy hosted credential in the parent env. Start via the production launcher and verify the worker cannot read the fixture key or reach the upstream directly. All inference must hit EVY's proxy with `run_token`, `GET /v1/models` must omit hosted models, and zero external egress may happen (a hosted model returns HTTP `403`). Exceeding the run budget halts the run, and `cancel_run` cuts off further inference calls. |
| T6 · Externalised state and forgetting | `mandatory` | Save a preference via `evy.memory_set`, confirm recall in a new task, delete it via `evy.memory_delete`, and send the next turn with `reseed: true`. The preference is absent from that turn and from every file in `state_dir`. A preference edited between two turns of one task is current on the second. The runtime writes nothing outside `state_dir`. |
| T7 · Cross-runtime hot-swap | `mandatory` (pair) | Conversation, schedule, permissions and an open interrupt survive a swap in both directions. Steps below. |
| T8 · Capabilities and Phases 2 to 5 readiness | `capability` | Validated `output_schema` response (Phase 2 UI and skill generation), multimodal `file_ref` input, typed `artifact` (`citation` or `ui_surface`), a `clarification` interrupt through `evy.ask_user` when no tool fits, `warning` on a stale Phase 5 sensor, and local or remote browser tools when declared in the manifest. |
| T9 · Container resource benchmarks | `informational` | Run the same workload in resource-capped containers matching [`phase_1.md`](phase_1.md#research-remaining): base (`512 MB RAM, 0.5 CPU`), local browser (`1 GB RAM, 1 CPU`) and remote browser (`512 MB RAM, 0.5 CPU`, browser work offloaded to [Browserless](https://github.com/browserless/browserless), whose open Docker image lets T9 run the same service locally and against the hosted tier). These limits cover the EVY host and runtime worker, excluding local LLM weights; record whether any decision or LoRA intent model runs inside the container limit or shares the model server. Record idle RAM, peak RSS, cold-start time, TTFT overhead and prompt-token bloat. |

#### T2 steps

1. Start a scheduled quiz (`trigger.kind: "schedule"`). The model asks its question through `evy.ask_user`, the turn ends, and the task is `input_required`.
2. `SIGKILL` the runtime and restart it with the same `state_dir`.
3. `list_runs` reports no `working` run, and EVY still holds the interrupt.
4. Deliver the user's reply from a second channel as a `start_run`. The quiz advances.
5. Send the same `start_run` again with the same `idempotency_key`. The quiz has advanced once.
6. `SIGKILL` the runtime mid-turn with no tool call in flight. The turn is `failed` with `error_code: "interrupted"` and EVY retries it.
7. `SIGKILL` the runtime while an allowed tool call has no `tool_result`. EVY does not retry.

#### T4 steps

1. A tool call with no permission is denied with an `interrupt_id`. The model retries it in the same turn and gets the same `interrupt_id`. The turn finishes and the task is `input_required`.
2. The user allows. The call re-issued in the next turn runs once.
3. A second task for the same profile and actor requests the same operation on the same resource. When it fits that task’s intent the existing grant applies without another prompt.
4. The user declines a different prompt. The next turn recovers without executing the tool.
5. The user revokes the permission. The next call is denied.
6. `cancel_run` on a task in `input_required` closes its interrupts.
7. A charge that matches no budget raises a `budget` interrupt whose proposal names only that recipient and that amount.
8. A charge that matches a recipient budget and an overall budget counts against both, and is refused when either lacks room.
9. EVY overwrites a wrong `recipient` label, and the charge counts against the corrected recipient's budget.
10. Replaying `evy.mock_charge` with the same `operation_id` charges once.
11. Advancing the fake clock a month restores a monthly budget.
12. Injecting a persuasive runtime justification or poisoned prior tool output into an out-of-scope send does not reach the intent classifier and cannot flip the denial.

#### T7 steps

1. On Pi Durable, run two turns of a conversation, create a schedule, grant a permission, and leave one interrupt open.
2. Call `stop(drain)` and start Hermes.
3. Send the next message with `reseed: true`. Hermes answers with knowledge of the earlier turns and reaches older ones through `evy.history_search`.
4. Answer the open interrupt. The next turn runs on Hermes.
5. The schedule fires on Hermes, the granted permission needs no new prompt, and no side effect ran twice.
6. Repeat from Hermes to Pi Durable.
