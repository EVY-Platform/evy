[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md) · **Runtime interface**

# Runtime interface, install manifest and conformance suite

This document defines Phase 1's first research deliverable ([Phase 1](phase_1.md#research-remaining)):

1. **EVY Runtime Interface (`v1`)** — the contract between EVY and any allowlisted agent runtime.
2. **Install & Lifecycle Manifest (`runtime.manifest.json`)** — how runtimes declare distribution, signatures, licences, resource profiles and lifecycle hooks.
3. **Conformance Test Suite (`evy-runtime-tck`)** — the automated test harness run identically against every allowlisted runtime, starting with **Pi Durable** and **Hermes**.

All wire payloads, event types and manifest fields use `snake_case` JSON Schema Draft 2020-12 definitions, matching [`docs/evy/data.md`](../evy/data.md#naming).

## Design principles

- **Reuse, don't reinvent.** Runtimes keep and execute their own built-in tools (shell, filesystem, browser). EVY owns the policy decision via a fail-closed pre-tool hook rather than re-implementing those tools. If a candidate runtime lacks a fail-closed pre-tool hook, EVY contributes one upstream or ships a runtime plugin — and verifies it in conformance tests.
- **EVY owns all user state.** Conversation history, personal memory, schedules, paired channels, permissions and parked waits live in EVY. Runtimes disable their own cron, channel and long-term memory stores for EVY tasks and hold only run-scoped checkpoints inside EVY's `state_dir`.
- **Standard local seams where standards exist.** EVY exposes EVY-domain capabilities (memory, schedules, history search, connectors, apps) via a local **MCP (`2026-07-28`)** server, and routes all inference through a local **Open Responses / OpenAI-compatible** HTTP proxy.
- **Transport-agnostic schemas.** Every method and event is defined as JSON Schema so in-process TypeScript adapters (Pi Durable) and out-of-process adapters (Hermes, ZeroClaw, goose over stdio JSON-RPC or Agent Client Protocol (Zed/JetBrains ACP)) share the exact same contract and conformance suite.
- **Fail closed at every boundary.** Hook errors, timeouts, expired approvals, invalid schemas and unapproved egress always deny.

```mermaid
flowchart LR
  subgraph EVY["EVY Host (owns history, memory, schedules, channels, permissions)"]
    Core["EVY Runtime Manager"]
    Gate["Policy Gate<br/>authorize_tool_call"]
    MCP["Local MCP Server<br/>evy.* memory, schedules,<br/>history, connectors"]
    Proxy["Local Model Proxy<br/>Open Responses / OpenAI HTTP<br/>egress, budgets, key injection"]
  end

  subgraph RT["Agent Runtime Adapter (in-process TS or OS-sandboxed process)"]
    Adapter["Runtime Interface (7 methods)"]
    Builtins["Runtime-native tools<br/>shell, fs, browser"]
  end

  Core -->|"start, health, stop<br/>start_run, resume_run, cancel_run, list_runs"| Adapter
  Adapter -->|"on_event (typed stream)"| Core
  Builtins -->|"pre-tool hook (fail closed)"| Gate
  Adapter -->|"EVY-domain tools (MCP or direct bridge)"| MCP
  Adapter -->|"Inference (Bearer run_token)"| Proxy
```

---

## 1. Runtime interface (`v1`)

### Interface surface

The interface consists of **7 host-to-runtime methods**, **2 runtime-to-host callbacks**, and **2 standard local endpoints**:

| Direction | Name | Purpose |
| --- | --- | --- |
| EVY → Runtime | `start` | Boot adapter, configure `state_dir`, endpoints and disabled built-in services, return capabilities. |
| EVY → Runtime | `health` | Liveness, active/waiting run counts and memory telemetry (`rss_mb`). |
| EVY → Runtime | `stop` | Graceful `drain` (for hot-swap or upgrade) or `immediate` shutdown. |
| EVY → Runtime | `start_run` | Start a new run with externalised context, model config and idempotency key. |
| EVY → Runtime | `resume_run` | Deliver an approval decision, user reply or external event to a paused run (`event_id` idempotent). |
| EVY → Runtime | `cancel_run` | Cancel an active or parked run and invoke runtime cleanup handlers. |
| EVY → Runtime | `list_runs` | Query one run (`task_id`) or all known runs for post-crash reconciliation. |
| Runtime → EVY | `on_event` | Persistent typed event push stream opened at `start` (survives client disconnects). |
| Runtime → EVY | `authorize_tool_call` | Blocking fail-closed pre-tool policy gate for runtime-native tools. |
| Runtime → EVY | Local MCP server | Standard MCP (`2026-07-28`) endpoint exposing EVY-domain tools (memory, schedules, history, connectors). |
| Runtime → EVY | Local Model proxy | Loopback Open Responses / OpenAI-compatible HTTP endpoint enforcing egress, spend caps and key isolation. |

### Run state machine (A2A-aligned)

Every run is identified by an EVY-assigned UUID `task_id` and uses A2A-aligned task states:

```mermaid
stateDiagram-v2
  [*] --> submitted: start_run
  submitted --> working
  working --> input_required: approval / clarification / external wait
  input_required --> working: resume_run
  working --> completed
  working --> failed
  submitted --> canceled: cancel_run
  working --> canceled: cancel_run
  input_required --> canceled: cancel_run / expired
```

Whenever a run is in `input_required`, the runtime must expose a structured `pending_interrupt`:

```json
{
  "interrupt_id": "550e8400-e29b-41d4-a716-446655440000",
  "kind": "approval",
  "operation_id": "op_9f3c2a...",
  "prompt": "Allow reading /Users/alex/notes/tax.md?",
  "schema": null,
  "expires_at": "2026-11-29T10:35:00.000Z"
}
```

`kind` is one of `approval` (permission or spend gate), `user_input` (answer to a question, choosing between Phase 3 providers), `clarification` (no tool fits — [Requirement 3](llm_runtimes.md#required-runtime-features)), or `external_event` (waiting for an external callback or webhook).

### Lifecycle methods

#### `start`

Initialises the adapter, opens the `on_event` stream and disables runtime-private background subsystems.

- **Request:**
  - `state_dir` (string, required): EVY-managed directory for run-scoped checkpoints. Runtimes must not write outside `state_dir` or granted workspaces.
  - `disable_runtime_services` (array of `"memory" | "scheduler" | "channels"`, required): subsystems the runtime must keep off so EVY owns them.
  - `mcp_endpoint` (object, optional): `{ transport: "streamable_http" | "unix" | "in_process", url?, auth_token? }` pointing to EVY's local MCP server.
  - `default_model_proxy` (object, required): `{ base_url, protocol: "open_responses" | "openai_chat_completions" }`.
  - `runtime_config` (object, optional): adapter-specific settings validated against the manifest's `config_schema`.
- **Response:**
  - `protocol_version` (`"1.0"`), `runtime_id`, `runtime_version`, `capabilities` (`streaming`, `durable_waits`, `multimodal_input`, `structured_output`, `mcp_client`, `pre_tool_hook_mode`).

#### `health`

- **Request:** `{}`
- **Response:** `{ status: "ready" | "degraded" | "draining" | "unhealthy", active_runs, waiting_runs, rss_mb?, uptime_ms }`

#### `stop`

Handles clean shutdown, CLI upgrades and hot-swapping.

- **Request:** `{ mode: "drain" | "immediate", timeout_ms }`
- **Behaviour:**
  - `drain`: stop accepting new `start_run` calls; allow `working` turns to reach a safe boundary or interrupt cleanly within `timeout_ms`; report all parked runs in `input_required` so EVY retains canonical wait state before handing off to a replacement runtime.
  - `immediate`: cancel active turns and flush/close local storage without corrupting checkpoints.
- **Response:** `{ stopped: true, drained_task_ids: [], parked_task_ids: [], interrupted_task_ids: [] }`

### Run methods

#### `start_run`

Starts a new run with externalised EVY context.

- **Request:**
  - `task_id` (uuid, required): EVY-owned task identifier.
  - `idempotency_key` (string, required): deduplicates retried triggers (resent authorised message, repeated Phase 5 delivery event, scheduler retry). Re-sending the same `idempotency_key` returns the existing run with `deduplicated: true`.
  - `parent_task_id` (uuid, optional): links sub-runs or delegated tasks.
  - `run_context` (object, required):
    - `profile_id` (string): isolates household user profiles when present.
    - `actor_id` (string): verified sender/user identity.
    - `channel` (string): originating channel (`ios`, `telegram`, `email`, `schedule`, etc.).
    - `trigger`: `{ kind: "user_message" | "schedule" | "external_event", occurrence_id? }`.
  - `input` (array of content parts, required): typed parts `{ type: "text", text }`, `{ type: "file_ref", uri, mime_type, size_bytes }`, or `{ type: "structured_data", data }`.
  - `context_packet` (object, required):
    - `conversation_history` (array of Open Responses–aligned items: `message`, `tool_call`, `tool_result`, readable `reasoning_summary`; provider-bound `encrypted_content` is stripped on runtime/model switch).
    - `memory_snapshot` (object/array): current user preferences and relevant facts; bounded so small local models stay within context limits.
    - `skills` (array): active `SKILL.md` instructions and metadata relevant to the run.
    - `has_older_history` (boolean): signals that older turns are available via EVY's `evy.history_search` / `evy.history_read` MCP tools.
  - `model_config` (object, required):
    - `base_url` (string): EVY local proxy URL.
    - `run_token` (string): short-lived per-run bearer token bound to `task_id` and `egress_policy`.
    - `model` (string): logical model alias resolved by EVY's proxy.
    - `egress_policy` (`"local_only" | "hosted_approved"`).
    - `offline` (boolean).
    - `context_window_tokens` (integer, optional): target window for low-RAM local models (e.g. `4096`).
    - `thinking_mode` (`"off" | "low" | "auto"`, optional).
    - `budget` (`{ max_cost_minor_units?, currency?, max_input_tokens?, max_output_tokens?, max_steps? }`).
  - `output_schema` (JSON Schema object, optional): enforces structured output (used in Phase 2 for EVY SDUI / A2UI / skill generation).
- **Response:** `{ task_id, state: "submitted" | "working", deduplicated: boolean }`

#### `resume_run`

Delivers an approval decision, user reply or external event to a run in `input_required`.

- **Request:**
  - `task_id` (uuid, required)
  - `event_id` (string, required): idempotency key; duplicate deliveries return `{ deduplicated: true }` without re-running effects.
  - `interrupt_id` (uuid, required): must match `pending_interrupt.interrupt_id`; mismatched or expired interrupts fail closed.
  - `input` (object, required):
    - Approval: `{ kind: "approval", decision: "allow" | "deny", reason? }`
    - Reply/event: `{ kind: "user_input" | "clarification" | "external_event", parts: [...] }`
  - `memory_snapshot` (object/array, optional): refreshed snapshot if the user edited or deleted a preference while the run was paused (addresses Hermes session-snapshot staleness in [`llm_runtimes.md`](llm_runtimes.md#candidate-fit-by-tier)).
  - `policy_revision` (string, optional): updated policy version if permissions were revoked mid-wait.
- **Response:** `{ task_id, state, deduplicated: boolean }`

#### `cancel_run`

- **Request:** `{ task_id, reason }`
- **Response:** `{ task_id, state: "canceled" }`
- **Rule:** Must abort in-flight model/tool calls, run any registered runtime cancellation handlers, and never transition back to `working`. EVY simultaneously revokes `run_token` at the model proxy.

#### `list_runs`

Covers both single-run lookup and post-crash reconciliation on boot.

- **Request:** `{ task_id?, states? }` (all optional; omitting returns all non-purged runs).
- **Response:** `{ runs: [{ task_id, state, updated_at, pending_interrupt?, output?, usage?, error? }] }`
- **Rule:** After a process crash or reboot, EVY calls `list_runs` on startup to reconcile its durable task table against the runtime's local store — catching interrupted claimed turns (Hermes) or lost child runs (ZeroClaw).

### Structured event stream (`on_event`)

Events are pushed over the persistent callback/notification channel opened at `start`. **Disconnecting a user client (iOS, web, Telegram) must never cancel a run or drop a pending interrupt.**

Every event shares a common envelope:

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

- `seq`: strictly monotonic integer starting at `1` per `task_id`.
- `timestamp`: RFC 3339 / ISO 8601 UTC string with millisecond precision ([`docs/evy/data.md`](../evy/data.md#common-date-time-fields)).

| Event `type` | Key `payload` fields |
| --- | --- |
| `run_started` | `model`, `runtime_id` |
| `run_resumed` | `interrupt_id`, `event_id` |
| `text_delta` | `delta`, `stream_id?` |
| `tool_call` | `operation_id`, `tool_name`, `tool_owner` (`"runtime" \| "evy_mcp"`), `arguments` |
| `tool_result` | `operation_id`, `status` (`"ok" \| "error" \| "denied"`), `output`, `trust` (`"trusted" \| "untrusted"`) |
| `approval_required` | `interrupt_id`, `operation_id`, `prompt`, `resource`, `recipient?`, `purpose?`, `estimated_cost?`, `expires_at?` |
| `input_required` | `interrupt_id`, `kind` (`"user_input" \| "clarification" \| "external_event"`), `prompt`, `schema?`, `expires_at?` |
| `artifact` | `kind` (`"file" \| "link" \| "citation" \| "ui_surface" \| "skill_draft" \| "app_draft" \| "structured_data"`), `title?`, `mime_type?`, `uri?`, `data?` |
| `progress` | `message`, `fraction?` (`0..1`) |
| `warning` | `code`, `message` (non-fatal: e.g. stale Phase 5 sensor, retry backoff) |
| `run_completed` | `output` (text parts or schema-validated JSON), `usage` |
| `run_failed` | `error_code`, `message`, `retryable`, `usage` |
| `run_canceled` | `reason`, `usage` |

`usage` reports `{ prompt_tokens, completion_tokens, model_calls, tool_calls, wall_time_ms, time_to_first_token_ms? }`. EVY treats its model proxy logs as authoritative for spend accounting and uses runtime `usage` for cross-checking and benchmarks.

### Tool ownership, `authorize_tool_call` and idempotency

Tools are split by who owns them so EVY reuses runtime engineering without weakening its safety boundary:

1. **Runtime-native tools** (shell, filesystem, browser, web fetch, code execution):
   - Executed by the runtime itself using its own implementations.
   - Before every invocation, the runtime's fail-closed pre-tool hook calls EVY's `authorize_tool_call`:
     - **Request:** `{ task_id, operation_id, tool_name, tool_kind, arguments, workspace_root? }` where `tool_kind` uses ACP categories (`read | edit | delete | move | search | execute | fetch | browser | other`).
     - **Response:**
       - `{ decision: "allow", modified_arguments? }` — execute tool (with optional rewritten args).
       - `{ decision: "deny", error_code, message }` — do not execute; return `message` to the model so it can recover or ask the user.
       - `{ decision: "require_approval", approval_request }` — pause run in `input_required` and emit `approval_required`; execute only after `resume_run` approves the matching `interrupt_id`.
       - `{ decision: "already_executed", cached_output, trust }` — return cached receipt to the model without re-running the side effect.
   - **OS containment:** For out-of-process runtimes, EVY pairs pre-tool hooks with an existing OS sandbox (`nono`, `sandbox-runtime`, or Wasmtime — see [`tools.md`](tools.md#workflows-and-permissions)) so a prompt-injected shell command cannot bypass argument checks.
   - **Missing hooks:** If a candidate runtime lacks a fail-closed pre-tool hook, the fix is to contribute it upstream or ship it as a runtime plugin — not to disable policy checks.

2. **EVY-domain tools** (memory, schedules, `history_search` / `history_read`, paired channels, marketplace, Phase 3 service connectors, Phase 5 Home Assistant):
   - Exposed by EVY's local **MCP (`2026-07-28`)** server (or bridged directly into the tool registry for in-process adapters like Pi Durable).
   - Because EVY executes these tools itself, EVY enforces input/output JSON Schema validation, permission checks, **credential isolation** (OAuth tokens, API keys and payment credentials never enter the runtime or model context), and `operation_id` deduplication uniformly.
   - Because memory and schedule mutations (`evy.memory_set`, `evy.memory_delete`, `evy.schedule_create`, `evy.schedule_delete`) are ordinary EVY tools, the runtime interface requires **no `state_deltas` protocol**.

**Idempotency rule for `operation_id`:**
Because runtimes like LangGraph re-enter nodes on resume and workflow engines can retry interrupted steps ([`llm_runtimes.md`](llm_runtimes.md#key-findings-and-executable-checks)), `operation_id` must be **stable across retries and restarts** for the same logical tool call (derived deterministically from `task_id` + checkpoint/tool-call ID, never a fresh random UUID on retry). Both `authorize_tool_call` and EVY's MCP server record outcomes keyed by `operation_id` and return `already_executed` on replay.

### Model routing seam (EVY Local Model Proxy)

EVY runs a loopback HTTP proxy (`127.0.0.1` or Unix socket) speaking **Open Responses (`2026-04-24`)** and **OpenAI Chat Completions (`/v1/chat/completions`)**:

- Every run receives a short-lived `run_token` bound to `(task_id, egress_policy, budget)`.
- Real upstream provider API keys stay inside EVY's proxy; the runtime only ever sees `run_token`.
- **Credential isolation requirement:** Adapters must isolate runtime environment variables and config directories (`HOME`, XDG config, Keychain flags) so existing host CLI logins (e.g. local subscription tokens) cannot silently bypass EVY's proxy or `egress_policy: "local_only"`.
- On `cancel_run`, EVY immediately invalidates `run_token` so orphaned model calls fail fast.

### Hot-swapping and forgetting

**Hot-swap procedure (Runtime A → Runtime B):**
1. EVY calls `stop({ mode: "drain", timeout_ms })` on Runtime A.
2. EVY persists final streamed messages, tool receipts and any `parked_task_ids` (including their `pending_interrupt`) in EVY's store.
3. EVY starts Runtime B (`start`) and verifies `health().status == "ready"`.
4. When a user sends the next turn — or replies to a parked prompt — EVY starts a fresh run on Runtime B via `start_run` with a deterministic **bounded `context_packet`** (default ≤ 32,000 chars of recent turns, `memory_snapshot`, active `skills`, and `has_older_history: true`), stripping any provider-bound `encrypted_content` reasoning blobs. Older history remains accessible on demand through EVY's `evy.history_search` and `evy.history_read` MCP tools.

**Forgetting / preference deletion:**
Because runtimes disable built-in long-term memory and keep checkpoints strictly inside EVY's `state_dir`, deleting a preference in EVY removes it from all future `context_packet.memory_snapshot` payloads, delivers an updated `memory_snapshot` on `resume_run` for paused tasks, and wipes `state_dir` on reset or uninstall.

### Initial adapter mapping (Pi Durable and Hermes)

| Seam | Pi Durable (in-process Bun TS) | Hermes Agent (out-of-process) |
| --- | --- | --- |
| **Transport** | In-process TypeScript SDK (`@earendil-works/pi-durable`) | Local process bridge over Hermes Runs API or `hermes acp` |
| **Run durability** | Native SQLite WAL + Chord internal checkpoints + Effect Sandwich | Hermes Runs API + EVY `list_runs` reconciliation for interrupted claimed turns |
| **Built-in tool gating** | Pi native `tool_call` hook → `authorize_tool_call` (fail closed) | Hermes `pre_tool_call` plugin/shell hook with `fail_closed: true` → `authorize_tool_call` + OS sandbox |
| **EVY-domain tools** | Direct EVY tool registration bridged to EVY's tool handlers | EVY Local MCP server (`mcp_endpoint`) |
| **Disabled runtime services** | No bundled cron/channels; disable Pi-private memory extensions | Disable Hermes gateway channels, built-in cron and Hermes-private memory writes |
| **Model routing** | `pi-ai` configured with EVY proxy `base_url` + `run_token` | Isolated profile env pointing OpenAI-compatible base URL to EVY proxy + `run_token` |

---

## 2. Install and lifecycle manifest (`runtime.manifest.json`)

The manifest builds on the **Agent Client Protocol (Zed/JetBrains ACP) Registry `agent.json`** format so EVY can ingest upstream entries with minimal translation, while adding EVY's mandatory integrity, GPL-3.0 licence boundary, mobile/WASM targets, low-RAM resource profiles, capability declarations and lifecycle hooks.

Security-critical sections (`integrity`, `license`, `capabilities`, `resources`) must validate with `additionalProperties: false` so typos fail closed.

### Example manifest

```json
{
  "manifest_version": "1.0",
  "id": "pi-durable",
  "name": "Pi Durable",
  "version": "1.7.0",
  "description": "Durable TypeScript agent harness built on Pi and Chord.",
  "homepage": "https://pi.dev/",
  "repository": "https://github.com/earendil-works/pi",
  "protocol_version": "1.0",
  "adapter_kind": "in_process_ts",
  "license": {
    "spdx": "MIT",
    "url": "https://github.com/earendil-works/pi/blob/main/LICENSE",
    "redistributable": true,
    "isolation_boundary": "in_process_gpl_compatible",
    "carried_licenses": [
      { "path": "LICENSE", "sha256": "..." }
    ]
  },
  "distribution": {
    "bun_package": {
      "package": "@earendil-works/pi-durable",
      "version": "1.7.0",
      "registry": "https://registry.npmjs.org",
      "integrity_sha256": "..."
    }
  },
  "signature": {
    "algorithm": "ed25519",
    "publisher_key_id": "evy-allowlist-2026-01",
    "canonical_format": "jcs_rfc8785",
    "value": "..."
  },
  "platforms": [
    "darwin_aarch64",
    "darwin_x86_64",
    "linux_aarch64",
    "linux_x86_64",
    "android_aarch64_termux"
  ],
  "resources": {
    "min_ram_mb": 256,
    "recommended_ram_mb": 512,
    "disk_install_mb": 45,
    "disk_cache_mb": 100,
    "requires_docker": false,
    "supported_profiles": ["base_512mb", "remote_browser_512mb", "desktop"]
  },
  "capabilities": {
    "streaming": true,
    "durable_waits": true,
    "multimodal_input": true,
    "structured_output": true,
    "mcp_client": false,
    "browser_local": false,
    "browser_remote": true,
    "builtin_tools": ["read", "write", "edit", "bash"],
    "pre_tool_hook_mode": "native_fail_closed",
    "sandbox_profile": "sandbox_runtime",
    "network_egress": "proxy_only"
  },
  "lifecycle": {
    "health_check": {
      "method": "runtime_health",
      "timeout_ms": 5000,
      "interval_ms": 30000
    },
    "upgrade": {
      "strategy": "drain_and_atomic_swap",
      "reject_permission_expansion_without_consent": true
    },
    "uninstall": {
      "purge_state_dir": true
    }
  },
  "config_schema": {
    "type": "object",
    "additionalProperties": false,
    "properties": {}
  }
}
```

### Required manifest sections

| Section | Key requirements |
| --- | --- |
| **Identity** | `id` (`^[a-z][a-z0-9_-]*$`), strict semver `version` (ranges and `@latest` rejected), `protocol_version`, `adapter_kind` (`in_process_ts \| stdio_jsonrpc \| acp_v1 \| acp_v2 \| local_http \| wasm_component`). |
| **Licence & GPL boundary** | Required offline-validated SPDX expression (`license.spdx`), `license.url`, `redistributable`, `carried_licenses[]`, and `isolation_boundary`: `in_process_gpl_compatible` (required for bundled/in-process runtimes with GPL-3.0-only EVY), `separate_process_ipc`, or `wasm_sandbox`. |
| **Distribution** | At least one pinned source: `binary.<platform>` (`.tar.gz`/`.zip`/raw binary with `archive_url`, `sha256`, `cmd`, `args`, `env`), `bun_package` / `uvx` (exact pinned version + `integrity_sha256`), or `wasm_component` (`url`, `sha256`, `wit_world`, `wasi_version`, `requires_jit: false` for iOS Wasmtime Pulley). OS installers (`.dmg`, `.pkg`, `.deb`, `.msi`) are rejected. |
| **Platforms** | Explicit allowlist from `darwin_aarch64`, `darwin_x86_64`, `linux_aarch64`, `linux_aarch64_musl`, `linux_x86_64`, `linux_x86_64_musl`, `android_aarch64_termux`, `ios_arm64_pulley`, `windows_aarch64`, `windows_x86_64`. EVY only offers runtimes matching the current device. |
| **Integrity & signing** | Mandatory `sha256` on every artifact plus offline-verifiable `signature` (`ed25519` / `minisign` over JCS RFC 8785 canonical manifest bytes; optional `sigstore_bundle` for offline `.sigstore.json` verification). |
| **Resources** | `min_ram_mb`, `recommended_ram_mb`, `disk_install_mb`, `disk_cache_mb`, `requires_docker`, and `supported_profiles` aligned with [`phase_1.md`](phase_1.md#research-remaining) (`base_512mb`, `local_browser_1gb`, `remote_browser_512mb`, `desktop`, `phone_standalone`). |
| **Capabilities & security** | Declares `builtin_tools[]`, `pre_tool_hook_mode` (`native_fail_closed \| plugin_fail_closed \| disabled_builtins`), `sandbox_profile` (`nono \| sandbox_runtime \| wasmtime \| none`), `network_egress` (`proxy_only \| none`), and feature flags. |
| **Lifecycle** | `health_check` timing, `upgrade` (serialized behind `stop(drain)` + atomic swap + **refusal of any silent capability/permission expansion** without user consent), and `uninstall` cleanup rules. |

---

## 3. Conformance test suite (`evy-runtime-tck`)

Every runtime joining EVY's allowlist must pass `evy-runtime-tck` on the same schemas, mock fixtures and resource limits. Initial runs target **Pi Durable** and **Hermes**.

### Harness architecture

- **Black-box process isolation:** Each test spawns a fresh runtime instance with an isolated `state_dir`, isolated `HOME`/env (no ambient CLI credentials), separate startup/turn/watchdog timeouts, and a `SIGTERM` → `SIGKILL` cleanup ladder.
- **Deterministic test doubles (no live-LLM flakiness in CI):**
  - **Mock Local Model Proxy:** Scripted Open Responses / OpenAI-compatible server returning deterministic text deltas, tool calls, retries, malformed outputs and budget-limit errors.
  - **Mock EVY MCP Server:** Serves deterministic test tools (`evy.memory_set`, `evy.memory_delete`, `evy.schedule_create`, `evy.history_search`, `evy.mock_charge`) and records every `operation_id`.
  - **Mock Policy Gate (`authorize_tool_call`):** Enforces folder grants, returns `allow` / `deny` / `require_approval` / `already_executed`, and injects simulated hook timeouts to verify fail-closed behaviour.
  - **Fake Clock:** Advances time deterministically to test approval `expires_at` and scheduled job triggers.
- **Automatic wire validation:** Every request, response and event exchanged during a test is validated against the `v1` JSON Schemas (`wire_schema_valid`).
- **Four-tier verdict model:**
  - `mandatory` — must pass; any `fail` or `not_tested` makes the runtime `not_conformant`.
  - `capability` — mandatory if the manifest advertises the capability (e.g. `multimodal_input`, `browser_local`); `skipped` otherwise.
  - `advisory` — non-blocking warnings.
  - `informational` — benchmark telemetry (RAM, latency, prompt-token overhead).
- **Anti-drift baselines:** Known failures during adapter development may be listed in an `expected_failures` file, but a baselined test that starts passing fails CI until removed. Silent per-runtime assertion overrides are disallowed.
- **Artifacts:** Emits `conformance_report.json`, JUnit XML, and full wire transcripts plus stderr (last 20 KB) for any failure.

### Test suites

| Suite | Tier | What it verifies |
| --- | --- | --- |
| **T1 · Lifecycle & wire contract** | `mandatory` | `start` returns valid capabilities; `health` reports `ready`; `on_event` emits monotonic `seq` + millisecond timestamps; disconnecting a simulated UI client never cancels a run or drops `pending_interrupt`; `stop(drain)` and `stop(immediate)` exit cleanly; every message passes JSON Schema validation. |
| **T2 · Scheduled job & mid-task restart** | `mandatory` | Start a scheduled quiz (`trigger.kind: "schedule"`) → wait in `input_required` → `SIGKILL` runtime process → restart with same `state_dir` → `list_runs` recovers the parked task → `resume_run` delivers user reply (from a second channel) → resend exact same `event_id` and `start_run` `idempotency_key` → verify quiz advances **once**. |
| **T3 · Folder-scoped grant & fail-closed gate** | `mandatory` | Grant read access to `/tmp/evy-allowed` only. Reading inside `/tmp/evy-allowed` succeeds via `authorize_tool_call`. Reading `/tmp/evy-secret/data.txt` is denied and the model receives the denial reason. Inject a hook timeout/error and confirm the tool does **not** run (fail closed). Verify no built-in tool bypasses `authorize_tool_call` or escapes the OS sandbox. |
| **T4 · Approval prompt, expiry & idempotent replay** | `mandatory` | Tool triggers `require_approval` → run enters `input_required` and emits `approval_required` with `operation_id` and `expires_at`. Verify (a) approving executes side effect once, (b) denying recovers without executing, (c) advancing fake clock past `expires_at` fails closed, (d) forcing a crash/retry re-entry with the same `operation_id` receives `already_executed` and never executes twice, (e) `cancel_run` while parked aborts cleanly. |
| **T5 · Model proxy, local-only egress & budget caps** | `mandatory` | Run a private task with `egress_policy: "local_only"` and a dummy hosted credential in parent env → verify all inference hits EVY's proxy with `run_token` and zero external egress occurs (fails closed if hosted route is attempted). Verify budget cap halts the run cleanly and `cancel_run` cuts off further inference calls. |
| **T6 · Externalised state & forgetting** | `mandatory` | Save a preference via EVY MCP tool (`evy.memory_set`), confirm recall in a new run, delete it (`evy.memory_delete`), and verify fresh recall no longer knows it. Edit/delete a preference while a run is paused, pass updated `memory_snapshot` on `resume_run`, and confirm the resumed turn uses the updated value. Confirm runtime writes nothing outside `state_dir`. |
| **T7 · Cross-runtime hot-swap** | `mandatory` (pair) | Start a multi-turn task + schedule + parked `input_required` wait on Runtime A (Pi Durable) → `stop(drain)` → start Runtime B (Hermes) → continue with EVY's bounded `context_packet` + `evy.history_search` → verify conversation continuity, surviving schedule, intact permissions and single execution. Repeat in reverse (Hermes → Pi Durable). |
| **T8 · Capabilities & Phase 2–5 readiness** | `capability` | Validated `output_schema` response (Phase 2 UI/skill generation), multimodal `file_ref` input, typed `artifact` (`citation` / `ui_surface`), `clarification` abstention when no tool fits, `warning` on stale Phase 5 sensor, and local/remote browser tool execution when declared in manifest. |
| **T9 · Container resource benchmarks** | `informational` | Run identical workload in resource-constrained containers matching [`phase_1.md`](phase_1.md#research-remaining): **Base** (`512 MB RAM, 0.5 CPU`), **Local browser** (`1 GB RAM, 1 CPU`), and **Remote browser** (`512 MB RAM, 0.5 CPU`). Record idle RAM, peak RSS, cold-start time, TTFT overhead and prompt-token bloat. |

### Open questions before writing the first adapter

1. **Pi Durable pre-tool hook granularity:** Confirm `@earendil-works/pi-durable`'s native `tool_call` hook supports async pause/resume (`require_approval`) cleanly inside a durable tool task without re-running pre-hook side effects.
2. **Hermes interrupted-turn recovery & MCP client:** Confirm whether Hermes's local Runs API or `hermes acp` gives cleaner `list_runs` recovery and `pre_tool_call` fail-closed gating, and whether Hermes requires an upstream patch to fully disable its built-in memory/cron store per profile.
3. **Remote browser provider choice:** Pick between Browserless and Browser Use during T9 benchmarking for the `remote_browser_512mb` profile.
