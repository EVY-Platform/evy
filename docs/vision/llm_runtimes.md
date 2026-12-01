[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · **LLM runtimes**

# LLM agent runtimes

EVY does not lock users into a single agent runtime. Users can hot-swap between runtimes on EVY's allowlist whenever they want, while EVY owns schedules, permissions, channels, pairing, conversation history, learned preferences, and the skill and app catalogues so swapping runtimes preserves the user's assistant.

This document defines the features a runtime must support to run EVY, how runtimes join the allowlist, and the scoring summary of 17 candidates as of **29 November 2026** (52 milestone criteria, 884 linked assessments, 414 upstream sources, and 5 executable checks on Linux ARM64 with Bun 1.4.5). See [Phase 1](roadmap.md#phase-1-personal-intelligence) in the roadmap and the candidate tracker in [Tools and protocols](tools.md#agent-runtimes).

## Required runtime features

To run EVY, an agent runtime must support eight requirements:

1. **Local install and headless lifecycle.** Installs locally with no cloud account, runs headlessly, and exposes a programmatic interface (SDK, RPC or stdio) EVY can start, health-check, stop and uninstall cleanly.
2. **Turn recovery and clean shutdown.** Deduplicates retried `start_run` calls, reports run state through `list_runs` after a crash or reboot, cancels in-flight work on `cancel_run`, and drains active turns on `stop(drain)`. EVY holds every wait itself, so the runtime never parks approvals or user prompts across restarts.
3. **Dynamic typed tools.** Accepts EVY-registered typed tools at runtime, validates inputs and outputs, preserves an operation ID on tool calls for idempotency, and can abstain or ask for clarification when no tool fits.
4. **Configurable model endpoints.** Sends all inference to EVY-configured local (offline) or approved hosted endpoints so EVY can enforce spend caps, local-only data egress and usage logs uniformly across every runtime.
5. **Structured event stream.** Emits streamed text, tool calls, tool results, files, links, progress and errors tied to a task ID so EVY clients render every runtime the same way. EVY creates and holds all interrupts itself.
6. **Broker every tool call.** All tools, including nested and extension calls, delegate execution to EVY’s local tool and credential broker. The worker accesses the workspace only through EVY’s ACP file handlers. A runtime joins the allowlist when the production launcher demonstrates that the worker and its descendants cannot read a granted workspace file directly.
7. **Externalised state.** Does not trap user data in a runtime-private store. Accepts EVY-supplied conversation context, memory and skill instructions per run and returns structured outputs so swapping runtimes preserves history, schedules and preferences.
8. **Open, local-first terms.** Requires no mandatory hosted service or account lock-in. The bundled default runtime must be compatible with EVY's GPL-3.0-only licence; other allowlisted runtimes must still be open and redistributable.

### Joining the runtime allowlist

Runtimes can add themselves to EVY's allowlist by supplying:

- **Install and lifecycle manifest:** an [ACP Registry](https://github.com/agentclientprotocol/registry/blob/main/FORMAT.md)-compatible manifest extended with pinned versions, mandatory integrity hashes and offline signatures, declared platforms and resource footprint (desktop, standalone phone, low-RAM ARM box or `wasm_component` / Wasmtime Pulley), SPDX licence and GPL-3.0 isolation metadata, and automated install, health-check, upgrade and uninstall hooks. EVY only offers runtimes compatible with the current device, with a default runtime covering all EVY targets.
- **Runtime adapter:** connects the runtime's native SDK, RPC or Zed/JetBrains ACP interface to EVY's [runtime interface](runtime_interface.md) and open protocol seams for the eight requirements above.
- **Conformance checks:** passes EVY's automated, crash-isolated [conformance test suite](runtime_interface.md#3-conformance-test-suite-evy-runtime-tck) (driven against a deterministic mock Open Responses proxy) covering mid-task restart, denied folder and tool grants, local-only model routing, duplicate event handling, and hot-swapping without losing history or scheduled jobs.

## Responsibility boundary

Breaking down the 52 requirements across Phases 1–5 showed that **most platform requirements belong to EVY, while each runtime owns most of the agent-execution logic** (its internal model loop, planning, retries and tool selection):

- **6 pure base runtime requirements (12%):** Local install and headless lifecycle (`install`), turn recovery and clean shutdown (`durable`), dynamic typed tools (`tools`), configurable local/hosted model endpoints (`models`), structured client event streams (`client`), and open local-first terms (`license`).
- **10 shared boundary requirements (19%):** Capabilities split between runtime hooks/footprint and EVY's own control plane (`policy`, `isolate`, `private`, `dedup`, `timers`, `cost`, `observe`, `skills`, `phone`, `hardware`). Two of these — **no ungated side effects** (`policy`/`isolate`) and **externalised state** (`memory`/`skills`/`timers`) — are promoted into the [eight required runtime features](#required-runtime-features) above so hot-swapping preserves both safety and user state.
- **36 EVY platform, skill, app and connector requirements (69%):** Pairing, messaging channels, identity binding, personal memory storage, SDUI and offline app replay, local 100,000-entry catalogue search, package signing/revocation, service connectors, signed marketplace listings, atomic last-unit sales, key management, home-device adapters and OS phone handoffs. Because EVY owns these layers, swapping runtimes does not disconnect channels, lose history or break saved apps.

Rather than inventing a new universal wire protocol between runtimes, EVY talks to runtimes by composing existing open standards where each fits — **MCP** (EVY-gated tools), **Zed/JetBrains ACP** (workspace file operations and optional subprocess control) or native SDK/RPC (adapter control), **Open Responses** (EVY's local model/egress proxy), optional **AG-UI** (client event streams), and **A2A** (remote cross-trust-boundary delegation only) — wrapped in EVY's thin host contract. See [Protocol seams](runtime_interface.md#protocol-seams) for the exact boundaries and limits of each standard.

## Candidate scoring matrix

Scores are out of 4 based on upstream source, docs and tests reviewed on 29 November 2026 (not full device benchmarks):

- **0** — No evidence of fit, or ruled out by the platform.
- **1** — Integration point only; EVY must build almost all behaviour.
- **2** — Partial implementation; at least one material gap remains.
- **3** — Most requirements covered; bounded integration or verification remains.
- **4** — Full documented scope covered.

Candidates are sorted by their **Base mean** across the 6 pure base requirements, then by their **Boundary mean** across the 10 shared boundary requirements. `Policy` and `Isolate` are shown alongside the 6 base scores because they govern Requirement 6 (no ungated side effects); `Phone` and `HW` ($50 home hardware) indicate platform reach for allowlist manifests.

| Runtime | Base (6) | Install | Durable | Tools | Models | Client | Licence | Policy | Isolate | Phone | HW | Boundary (10) |
| --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Pi** (v1.7.0 + Durable) | **3.33** | 3 | 4 | 3 | 3 | 3 | 4 | 2 | 2 | 2 | 1 | 2.00 |
| **LangGraph JS** (v1.7.5) | **3.33** | 3 | 4 | 3 | 3 | 3 | 4 | 2 | 0 | 0 | 1 | 1.50 |
| **ZeroClaw** (main) | **3.17** | 3 | 3 | 3 | 3 | 3 | 4 | 2 | 3 | 2 | 2 | 2.50 |
| **Hermes Agent** (main) | **3.17** | 3 | 3 | 3 | 3 | 3 | 4 | 2 | 2 | 2 | 2 | 2.40 |
| **OpenClaw** (main) | **3.17** | 3 | 3 | 3 | 3 | 3 | 4 | 2 | 2 | 2 | 2 | 2.40 |
| **Mastra** (`@mastra/core` 1.86.0) | **3.17** | 2 | 4 | 3 | 3 | 4 | 3 | 2 | 2 | 0 | 2 | 2.10 |
| **IronClaw** (main) | **3.00** | 3 | 2 | 3 | 3 | 3 | 4 | 2 | 3 | 0 | 1 | 2.10 |
| **QwenPaw** (v2.3.0.post1) | **3.00** | 3 | 2 | 3 | 3 | 3 | 4 | 2 | 2 | 0 | 1 | 2.00 |
| **Letta Code** (v0.34.72) | **3.00** | 3 | 2 | 3 | 3 | 3 | 4 | 2 | 2 | 0 | 1 | 2.00 |
| **nanobot** (v0.4.2) | **3.00** | 3 | 2 | 3 | 3 | 3 | 4 | 2 | 2 | 1 | 1 | 2.00 |
| **goose** (v1.61.1) | **3.00** | 3 | 2 | 3 | 3 | 3 | 4 | 2 | 2 | 0 | 1 | 1.70 |
| **PicoClaw** (main) | **2.83** | 3 | 2 | 3 | 3 | 2 | 4 | 2 | 2 | 3 | 2 | 2.20 |
| **AstrBot** (v4.30.0-beta.2) | **2.83** | 3 | 2 | 3 | 3 | 3 | 3 | 2 | 2 | 2 | 1 | 2.00 |
| **Linger** (main) | **2.67** | 3 | 2 | 3 | 3 | 3 | 2 | 2 | 2 | 0 | 2 | 1.90 |
| **NanoClaw** (main) | **2.50** | 2 | 2 | 3 | 3 | 2 | 3 | 2 | 3 | 0 | 1 | 1.90 |
| **OpenBot** (`getopenbot` 0.6.1) | **2.33** | 3 | 2 | 3 | 2 | 3 | 1 | 2 | 0 | 0 | 1 | 1.10 |
| **minimind** (hosted) | **1.00** | 0 | 2 | 2 | 0 | 2 | 0 | 1 | 0 | 0 | 0 | 0.60 |

## Candidate fit by tier

### Tier 1 · Strongest candidates

All five score 3.17–3.33 on the 6 pure base requirements with MIT or MIT/Apache-2.0 licensing, local APIs/SDKs and documented durable wait mechanics:

- **Pi (`v1.7.0` + Pi Durable):** Ties #1 on pure base primitives (3.33). MIT-licensed TypeScript SDK and RPC mode; Pi Durable proved restart-safe waits, approval expiry, cancellation and duplicate-webhook handling in local checks; Termux Android guide exists. *Adapter work:* base Pi extensions run with host privileges, so EVY must confine the Pi worker, forward built-in tool calls to the broker and disable tools it cannot forward. (Optional `pi-chat` is Apache-2.0 and pins an older peer dependency.)
- **ZeroClaw:** Leads the combined 16-requirement view (2.75; Base 3.17, Boundary 2.50). Rust daemon dual-licensed MIT/Apache-2.0 with Gateway API, ACP, Wasmtime plugin isolation (`isolate: 3`), priced-model budgets and Raspberry Pi / Termux docs. *Adapter work:* SQLite procedure recovery is opt-in and falls back to volatile state on init failure; interrupted child runs can be reported lost; mobile plugin parity needs testing.
- **Hermes Agent:** Base 3.17, Boundary 2.40; MIT. Local Runs API with streaming, approval and cancellation, fail-closed pre-tool hooks, Android Termux guide and strong Home Assistant support. *Adapter work:* an interrupted claimed turn can still need explicit resolution; in-process plugins need external containment; active sessions hold a memory snapshot after edits.
- **OpenClaw:** Base 3.17, Boundary 2.40; MIT (built on Pi). Local WebSocket Gateway, Lobster approval/input gates with resume tokens, and strong memory-purge recovery tests. *Adapter work:* installed Gateway plugins run in-process as trusted code; phone apps are companion nodes rather than standalone hosts.
- **LangGraph JS (`v1.7.5`):** Ties #1 on pure base primitives (3.33); MIT embeddable graph engine with SQLite thread checkpoints and `interrupt()`/`resume`. *Adapter work:* lowest boundary score in Tier 1 (1.50) — no built-in sandboxing (`isolate: 0`) or phone host (`phone: 0`), `better-sqlite3` needs verification under Bun on ARM, and resuming an `interrupt()` re-enters the node from the top (see executable checks below).

### Tier 2 · Viable allowlist candidates with durability, packaging or licence trade-offs

The `durable` column above was scored before EVY moved waits and approvals out of the runtime. Because runtimes no longer park approvals across restarts, candidates that scored `durable: 2` only for approval parking (especially IronClaw and PicoClaw) need re-scoring against `start_run` idempotency, `stop(drain)` and `list_runs` recovery.

- **Mastra (`@mastra/core` `1.86.0`):** Base 3.17; strongest documented client streams (4) and persisted workflow snapshots (4), mostly Apache-2.0. Needs consumer packaging (`install: 2`), has no phone host (`phone: 0`), restricts enterprise features such as FGA to a separate licence, and workflow recovery can re-execute an interrupted step whose side effect already fired.
- **IronClaw:** Base 3.00, Boundary 2.10; MIT/Apache-2.0 Rust runtime with Wasmtime capability/egress isolation (`isolate: 3`), host credential injection and pre-call dollar budgets. Pending approval/budget gate resolution across restarts is not yet wired to a production caller (`durable: 2`), and no phone host is documented.
- **QwenPaw (`v2.3.0.post1`), Letta Code (`v0.34.72`), nanobot (`v0.4.2`), goose (`v1.61.1`):** All score 3.00 on base primitives with MIT or Apache-2.0 licences and local interfaces (HTTP/SSE, App Server WebSocket, Python SDK, ACP). Each stalls at `durable: 2` — none proves crash-safe resumption of pending human approvals across restarts and upgrades (for example, Letta tears down pending approvals if the sole local subscriber disconnects; nanobot skips missed cron fires while down; goose archived its Android host).
- **PicoClaw:** Base 2.83, Boundary 2.20; permissive Go binary with the strongest small-board and standalone Android evidence (`phone: 3`), but pre-1.0, lacks durable approval checkpoints (`durable: 2`) and needs richer client task/progress protocol work over MQTT (`client: 2`).
- **AstrBot (`v4.30.0-beta.2`):** Base 2.83; scoped local API and role-based execution sandbox, but **AGPL-3.0** (requires legal review alongside GPL-3.0-only EVY), deletes one-off reminders after a failed delivery attempt and lacks upgrade-safe waiters.

### Tier 3 · Blocked as default or allowlisted runtimes today

- **NanoClaw:** Base 2.50; MIT host with strong per-agent Docker isolation and a credential gateway (`isolate: 3`), but the multi-process Docker requirement rules out embedded, phone and low-RAM hosts (`install: 2`, `phone: 0`), and late approvals after restart can force an agent retry.
- **Linger:** Base 2.67; strong local wiki and explicit connector-write deduplication (`dedup: 3`), but modified Apache terms restrict managed services and removing frontend branding (`license: 2`), connectors/voice require third-party APIs, and Pi mode bypasses its guardrail judge.
- **OpenBot (`getopenbot` `0.6.1`):** Base 2.33; first boot downloads `@meetopenbot/openbot` from npm with **no `LICENSE` file or `package.json` licence field** (`license: 1`), blocking redistribution. Pending approvals also live in process memory (`durable: 2`) and plugins execute unsandboxed in-process (`isolate: 0`).
- **minimind:** Base 1.00; hosted-only service with no local runtime, no local inference and no open-source licence (`install: 0`, `models: 0`, `license: 0`). Incompatible with EVY's local-first model.

## Key findings and executable checks

Five focused checks ran on **Linux ARM64 with Bun 1.4.5**, networking disabled and simulated inputs, to verify durability, interrupts and deletion beyond upstream documentation:

1. **Pi Durable — Restart, duplicate delivery, approvals and polling:** After an interrupted mock build and SQLite reopen, only one build existed; a retried webhook returned `duplicate`; cancelling a parked job ran its cancellation handler; an approval gate blocked both denied and expired requests; and durable polling completed after sleeping across four attempts. This worked because the example passed an explicit provider idempotency key.
2. **LangGraph JS `1.7.5` — Resume an approval:** Resuming a thread after `interrupt()` re-entered the node from the beginning (2 node entries for 1 approved effect). Any external write placed before an interrupt therefore requires idempotency protection outside the graph.
3. **OpenBot `0.6.1` — Delete a preference:** Deleting a stored preference cleared fresh recall, but the original text remained in the append-only log until explicit compaction was run — and retaining past transcripts leaves open whether later runs can re-learn it.

Four cross-cutting conclusions drive the roadmap's runtime contract:

- **Idempotency cannot live only in the runtime.** Because LangGraph re-enters nodes, Mastra can re-run interrupted steps, and single-device deduplication cannot stop two devices racing for the last item on a marketplace, EVY must attach stable operation IDs to tool calls and rely on authoritative services for atomic writes and single charges.
- **No runtime enforces EVY's full permission model out of the box.** Every candidate scored at most `2` on `policy` (actor, resource, recipient, purpose and spend across every path), and most run built-in tools or plugins with host privileges. Requirement 6 therefore requires brokered tool execution and worker isolation. Hooks can preflight a call. The authoritative decision occurs inside EVY before execution.
- **Keeping user state in EVY solves both forgetting and hot-swapping.** Across Hermes, Letta, OpenClaw, nanobot, QwenPaw and OpenBot, deleted preferences can linger in transcripts, Git history, session snapshots or uncompacted logs. Externalising schedules, memory, history and catalogues into EVY (Requirement 7) lets users inspect, delete and swap runtimes cleanly.
- **Phone background execution and $50 hardware remain unbenchmarked.** No runtime has verified standalone iOS hosting, unattended Android execution across OS sleep, or measured idle/peak RAM and wall power on a complete $50 ARM box. Allowlist manifests must therefore declare supported platforms and resource profiles so EVY only offers runtimes suited to the current device.

## Conformance trials and open decisions

Initial conformance testing targets **Pi Durable** and **Hermes**. Every runtime joining EVY's allowlist should be tested on the same hardware, model, tool schemas and fixtures across five end-to-end trials (derived from the [runtime requirements inventory](roadmap.md#phase-1-personal-intelligence)):

| Phase | Trial |
| --- | --- |
| **1** | Schedule a recurring quiz, reboot while waiting for a reply, answer on a second channel and resend the reply (quiz advances once). Revoke a paired phone and confirm access fails. Deny external-model sharing on a private route task and verify data stays local. Inspect and delete a learned preference, then verify fresh recall. Hot-swap to a second allowlisted runtime and confirm history, permissions and schedules survive. |
| **2** | Author a research skill and surf app, publish by default (and privately on request), search a 100,000-entry local catalogue on a second install, pin/verify the release and run the saved UI offline without a model. Block a tampered release and block unrelated file/network access from a sandboxed skill. |
| **3** | Compare two providers (including a provider-only feature such as a child seat), switch before approval, drop the confirmation mid-booking, restart EVY and reconcile the single booking without a duplicate charge. Replay a saved connector without a model. |
| **4** | Share revocable free/busy times without exposing calendar entries. Publish a signed listing offline, verify signed edits/withdrawals from another client, and race two buyers across two seller devices for the final unit (one order, one charge). |
| **5** | Toggle one permitted light offline, read back observed state, detect a stale sensor or disconnected controller, and handle a repeated after-dark delivery event without double notifications. |

**Open product decisions affecting runtime conformance:**

- Which phone operating systems must host unattended jobs at launch (vs. acting as paired remote clients)?
- Which messaging channels and launch regions are mandatory on day one?
- What RAM, idle power, latency and hosted-spend ceilings define an acceptable run on Phases 1–5 hardware?
- Must one home box isolate profiles for multiple household members?
- Will EVY coordinate parallel specialist agents or delegated agent-to-agent tasks alongside tool calls?
