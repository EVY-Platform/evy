[Vision](vision.md) · [Roadmap](roadmap.md) · **Tools and protocols** · [LLM runtimes](llm_runtimes.md)

# Tools and protocols

Desk research as of 29 November 2026. We have not benchmarked these candidates yet, and the potential approaches below still need further research and hands-on testing. Before adopting anything on this list, check its security history, hardware compatibility and licence, including whether we can redistribute it with GPL-3.0-only EVY. See the [roadmap glossary](roadmap.md) for EVY terms.

## Evaluation labels

| Status | Meaning |
| --- | --- |
| Start here | Run this experiment first. |
| Compare | Test against the starting candidate or other options in the group. |
| Complement | Pair with another tool to cover a different part of the job. |
| Fallback | Use only when the preferred route fails or does not exist. |
| Later | Hold off until the phase or prerequisite named in the row. |
| Reference | Read for design ideas or data; nothing here to adopt. |
| Restricted | Terms, platform rules or regional limits block general use. |

## Staying up to date with tools and techniques

We check the [Thoughtworks Technology Radar](https://www.thoughtworks.com/radar) twice a year by subscribing to its release newsletter:

- Scan the Tools and Techniques quadrants for new entries and moved rings.
- Read why an entry moved, especially when Thoughtworks flags a drawback on something EVY is considering.
- When an entry answers an open roadmap question, link it in the right section below and add one test that settles the question for EVY. For example, a new agent isolation technique is worth testing if it lets a booking skill look up a reservation while blocking cancellation on our target ARM board.
- Supplement the Radar with cross-protocol catalogues such as [agenticweb.wiki](https://agenticweb.wiki/map/index.md) and the [Unfold Agent Standards Catalogue](https://docs.unfoldhq.dev/unfold/research/agent-standards/). Radar Vol. 35 (4 Nov 2026, which renamed "Hold" to "Caution" and moved NIST post-quantum cryptography to Adopt) did not cover open commerce wire protocols.

## Agent runtimes

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

EVY does not invent a new universal agent wire protocol. Each allowlisted runtime owns its internal agent loop, while EVY owns the host boundary (sandbox, secretless model/egress proxy, fail-closed MCP tool gate and canonical state) and communicates with runtimes over open standards where they fit (**MCP**, **Zed/JetBrains ACP** or native SDK/RPC, **Open Responses**, optional **AG-UI**, with **A2A** reserved for remote delegation). Initial integration testing targets Pi Durable and Hermes; see [LLM agent runtimes](llm_runtimes.md) for the protocol seams, host contract, 17-runtime scoring summary and conformance trials.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Zed/JetBrains ACP](https://agentclientprotocol.com/) & [ACP Registry](https://github.com/agentclientprotocol/registry) | Complement | Apache-2.0 local subprocess protocol (`v1` stable; `v2` preview Nov 2026) and `agent.json` manifest format for controlling local agents over stdio. Distinct from IBM's merged ACP, AGNTCY's archived `acp-spec` and commerce ACP. | Subprocess lifecycle, `mcpServers` injection, `session/resume`, and verifying that EVY's sandbox and MCP gate catch adapters that bypass `fs/*` callbacks or drop approvals on restart. |
| [Omnigent](https://omnigent.ai/releases) | Reference | Apache-2.0 multi-runtime engineering host (~1M-LOC Python) wrapping 23 harnesses behind OS sandboxes, a secretless L7 egress proxy and mid-session harness switching. | Study its cross-harness policy plane, L7 egress proxy and adapter layout; too heavy for mobile or a $50 ARM box. |
| [Hermes Agent](https://hermes-agent.nousresearch.com/docs) | Compare | Personal assistant with memory, skills and scheduling. | Offline setup, small models, task recovery and permission checks. |
| [Linger](https://heylinger.com/) | Compare | Desktop personal agent that stores memory locally and works with Pi, Claude Code or Codex. | Run a scheduled routine offline with Pi and a local model. Restart Linger and check whether the routine resumes with its saved context. |
| [minimind](https://minimind.org/) | Compare | Hosted agent platform with scheduled workflows that can wait for events. | Schedule a reminder that waits for a reply, disconnect the client, then reconnect and reply. Check whether the workflow resumes exactly once. |
| [OpenClaw](https://docs.openclaw.ai/) | Compare | Full personal-agent runtime built on Pi. | Compare install footprint, channels, scheduling, local models, isolation and extension maintenance against Hermes. |
| [Pi](https://pi.dev/) | Compare | MIT harness with an SDK and RPC interface; [1.7.0](https://github.com/earendil-works/pi/releases) as of 27 Nov 2026. | Embedding, skill reuse, model routing and durable execution. Measure how much scheduling, permissions and personal memory EVY would have to build on top. |
| [OpenBot (getopenbot)](https://docs.getopenbot.com/introduction/) | Compare | Local-first event harness with file storage and plugins. Unrelated to OpenBot (CopilotKit) under Apps and interfaces. | State recovery, plugin boundaries, local inference and remote access. |
| [PicoClaw](https://github.com/sipeed/picoclaw) | Compare | Go assistant for small boards. Pre-1.0, and the maintainer warns against production use. Its tiny RAM figure leaves out model inference. | Idle RAM, CPU, power draw and tool reliability on ARM. |
| [ZeroClaw](https://github.com/zeroclaw-labs/zeroclaw) | Compare | Modular Rust personal agent. | Compare ARM builds, idle resource use, local model support, scheduling and security against PicoClaw. |
| [QwenPaw (formerly CoPaw)](https://github.com/agentscope-ai/QwenPaw/releases/tag/v2.3.0.post1) | Compare | Personal assistant with built-in llama.cpp inference. A [scheduled task](https://github.com/agentscope-ai/QwenPaw/blob/v2.3.0.post1/website/public/docs/cron.en.md) can reuse an existing conversation. | Pick a quiz topic in chat, schedule the quiz, then restart the device. Does the local model use the original topic and deliver the quiz once? |
| [nanobot (HKUDS)](https://github.com/HKUDS/nanobot/releases/tag/v0.4.2) | Compare | Python assistant with Telegram, email and local model support. Its [scheduler](https://github.com/HKUDS/nanobot/blob/v0.4.2/docs/automations.md#delivery-and-reliability) skips reminders due while the gateway is down. | Take the gateway offline across both a one-off and a recurring reminder. Check what the user sees about the missed reminders and when delivery resumes. |
| [AstrBot](https://github.com/AstrBotDevs/AstrBot/releases/tag/v4.30.0-beta.2) | Compare | Messaging assistant with Ollama support. It reloads saved schedules but removes a [one-off reminder](https://github.com/AstrBotDevs/AstrBot/wiki/en-use-proactive-agent) after a failed delivery attempt. | Disconnect the chat channel just before a reminder fires. Reconnect and check whether the user can see the failure and retry. |
| [goose](https://github.com/aaif-goose/goose/releases/tag/v1.61.1) | Compare | Rust agent EVY can drive through the Agent Client Protocol. It supports local models and [scheduled recipes](https://goose-docs.ai/docs/guides/recipes/session-recipes/). | Enable the scheduler in headless mode. Restart goose after a recipe sends a message and count deliveries. Compare idle RAM with Pi on the same board. |
| [Letta Code](https://github.com/letta-ai/letta-code/releases/tag/v0.34.72) | Compare | Agent with on-device memory across conversations. [Local schedules](https://docs.letta.com/configuration/schedules) require an open CLI or desktop session. | Save a study preference, close the session across a quiz deadline, then reopen it. Check whether the quiz arrives and whether a new conversation recalls the preference. |
| [Mastra](https://github.com/mastra-ai/mastra/releases/tag/%40mastra/core%401.86.0) | Compare | Embeddable TypeScript agent and workflow engine with local libSQL storage. [Scheduled delivery](https://mastra.ai/docs/workflows/scheduled-workflows#delivery-guarantees) can miss an occurrence, and [workflow recovery](https://mastra.ai/docs/workflows/overview#restarting-active-workflow-runs) can repeat an interrupted step. | With Bun on ARM, stop the runtime after a test inbox accepts a message but before the workflow saves the result. Restart and count deliveries. |
| [LangGraph](https://github.com/langchain-ai/langgraphjs/releases/tag/%40langchain/langgraph%401.7.5) | Compare | Embeddable agent engine with [SQLite checkpoints](https://docs.langchain.com/oss/javascript/langgraph/persistence). Its documented [cron API](https://docs.langchain.com/langsmith/cron-jobs) runs in LangSmith Agent Server. | Use a local timer to start a task under Bun on ARM. Reboot while it waits for approval, then approve it and check that the tool runs once. |

## Messaging

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

Which channels let someone start a private task in one place and continue it elsewhere? Telegram and email are a good first pair, with push services for reminders.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Telegram Bot API](https://core.telegram.org/bots/api) | Start here | Bot messaging API. Bot chats are not end-to-end encrypted. | Direct messages, account linking and scoped access. |
| [IMAP](https://www.rfc-editor.org/rfc/rfc9051.html) / [SMTP](https://www.rfc-editor.org/rfc/rfc5321.html) / [JMAP](https://jmap.io/) | Start here | Standard email protocols. | Account linking, threading, attachments, forwarded mail and unknown senders. Check the mail provider's DMARC result for domain authenticity, and verify that each reply matches the linked user and task before acting. |
| [Web Push](https://www.rfc-editor.org/rfc/rfc8030.html) | Start here | Standard browser push with encrypted payloads and keys each EVY generates locally. On iPhone, the user adds the web app to the Home Screen and allows notifications. Apple, Google or Mozilla still route the message. | Subscribing, revoking, key rotation and delivery. |
| [Hermes messaging gateway](https://hermes-agent.nousresearch.com/docs/user-guide/messaging) / [OpenClaw channels](https://docs.openclaw.ai/channels/index.html) | Compare | Built-in channel adapters tied to specific runtimes; compare against EVY-owned channels so swapping runtimes does not disconnect linked accounts. | Setup, private identity linking, session continuity, media, access revocation and scheduled notifications. |
| [Slack API](https://docs.slack.dev/) | Compare | Work and group chat API. | Direct messages, account linking, workspace approvals and scoped access. |
| [Matrix](https://spec.matrix.org/latest/) | Compare | Open, self-hostable messaging with federation and bridges to other networks. | Private rooms, encryption and access revocation. |
| [signal-cli](https://github.com/AsamK/signal-cli) | Compare | Unofficial Signal client. | Maintenance risk, account setup, Signal's terms and end-to-end encryption boundaries. |
| [ntfy](https://docs.ntfy.sh/) | Compare | Self-hostable notification server (Apache-2.0 or GPLv2). Its iOS app relies on ntfy.sh to pass a message ID, then fetches the body from the user's server. | Evaluate both as a ready-made tool and as a blueprint for an EVY relay. |
| [Twilio Messaging](https://www.twilio.com/docs/messaging) | Later | Phase 6 paid SMS service. Never send sensitive data or approve sensitive actions by SMS alone. | Delivery, number provisioning, opt-in and carrier costs. |
| [UnifiedPush](https://unifiedpush.org/) | Later | Phase 6 push standard for the Android launcher with self-hostable distributors like ntfy. Works without Google services, not on iOS. | Compare against Google FCM, which requires a Firebase project and service account. |
| [APNs](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns) | Restricted | Apple's only way to notify a native iOS app. Sending requires a signing key from the app publisher's Apple account, so a self-hosted EVY needs the publisher's relay. | Relay an ID only, with the app fetching and decrypting the message from EVY. |

Third-party messaging providers may retain messages, require accounts or charge fees.

## Models and costs

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

Which requests can run locally, and what do they cost?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [llama.cpp](https://github.com/ggml-org/llama.cpp) | Start here | Portable local inference baseline. | Quantized weights, peak RAM, context length and tool-call accuracy on modest ARM and desktop hardware. |
| [SetFit](https://huggingface.co/docs/setfit/index) | Start here | Few-shot classifier with multilabel and ONNX support. Answers one question: does this match a known skill, app or scheduled skill? Labels stay fixed at training, so EVY searches the skill and app catalogues for new entries. | Unseen and mixed requests, confidence thresholds and abstention. Evaluate intent and slot extraction separately. |
| [Gemma 4 E2B](https://huggingface.co/google/gemma-4-E2B-it) / [E4B](https://huggingface.co/google/gemma-4-E4B-it) | Start here | Google on-device models (April 2026, Apache 2.0) with built-in function calling; Google lists ~2.9 GB and ~4.5 GB quantized. | Tool-call accuracy on EVY tasks, peak RAM and tokens per second on a laptop and a low-memory ARM board. |
| [Ollama](https://github.com/ollama/ollama) | Compare | Model packaging and local serving wrapper. | Startup time, offline install, resource overhead and supported model licences. |
| [Qwen3.5 2B / 4B](https://huggingface.co/Qwen/Qwen3.5-4B) | Compare | Apache 2.0 models (February 2026) with documented tool calling. | Run the same EVY tool calls against Gemma 4; compare context memory and thinking-mode latency. |
| [Granite 4.2 3B](https://huggingface.co/ibm-granite/granite-4.2-3b) | Compare | IBM Apache 2.0 model (August 2026) trained for tool calling, with thinking and non-thinking modes. | Run the same tool calls in both modes on the ARM board; record correct calls and response time. |
| [LiteLLM](https://github.com/berriai/litellm) | Complement | Optional gateway and spend tracker for hosted model calls alongside local inference. | Bring-your-own credentials, data minimisation, hard budget caps and dependency audit. |
| [Open Responses](https://agenticweb.wiki/protocols/open-responses/) | Start here | Apache-2.0 multi-provider inference API (`2026-04-24`, hosted at LF AAIF) defining `/v1/responses`, WebSocket streaming and structured items. Used as the inference seam at EVY's local secretless model/egress proxy. | Local proxy routing, budget caps, synthetic `run_token` isolation and stripping provider-bound `encrypted_content` on runtime switch. |
| [LiteRT-LM](https://github.com/google-ai-edge/LiteRT-LM) | Later | Phase 6 edge inference runtime. | Compare supported hardware, real RAM and power draw against llama.cpp; do not assume an accelerator exists. |
| [RouteLLM](https://arxiv.org/abs/2406.18665) | Reference | 2024 paper on routing between stronger and weaker models. | Use its framework to measure escalation cost and quality on EVY tasks. |
| [BFCL v4](https://gorilla.cs.berkeley.edu/leaderboard.html) | Reference | Independent academic function-calling benchmark (last updated 12 April 2026). None of the small models above appear on it; their published scores are vendor-run. | Use it to design EVY test cases, not to rank models. Check weight redistribution and commercial terms for every model. |
| [LFM3-1.7B](https://huggingface.co/LiquidAI/LFM3-1.7B) | Restricted | Liquid AI 1.7B local tool-calling model (October 2026), ~1 GB quantized. Its licence strips commercial rights at $10M+ annual revenue. | Test tool accuracy. Let users download it themselves; never bundle it. |
| [FunctionGemma 270M](https://huggingface.co/google/functiongemma-270m-it) | Restricted | Tiny 270M function-calling model built for fine-tuning, gated behind Google's Gemma terms. | Compare a fine-tuned version against SetFit for routing; check whether the licence allows redistribution. |

Treat [Xybrid device benchmarks](https://www.xybrid.ai/leaderboard?platform=mobile) (Nov 2026) with the same caution. They are vendor-run with spotty coverage and wide swings by chip and model. Use them to design tests, not to predict a $50 EVY box.

### Running models locally

Pick a model that fits in RAM alongside EVY, its tool definitions and the conversation history. For a text-only baseline, install llama.cpp, download [`Qwen3.5-2B-Q4_K_M.gguf`](https://huggingface.co/unsloth/Qwen3.5-2B-GGUF/tree/main) (1.28 GB) and run [`llama-bench`](https://github.com/ggml-org/llama.cpp/blob/master/tools/llama-bench/README.md) (separate prompt and generation speed) and [`llama-server`](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) (local chat API on `http://127.0.0.1:8080`, 4,096-token context):

```sh
llama-bench -m Qwen3.5-2B-Q4_K_M.gguf -p 512 -n 128
llama-server -m Qwen3.5-2B-Q4_K_M.gguf -c 4096 --host 127.0.0.1 --port 8080
```

| Tool | Status | When to try it | What to measure |
| --- | --- | --- | --- |
| [MLX LM](https://github.com/ml-explore/mlx-lm) | Compare | Apple silicon Macs running an MLX quantization of the same model. | Peak unified memory and response time against llama.cpp at the same context length and similar weight precision. |
| [FreeToken](https://github.com/FlashML-org/FreeToken) | Compare | Mixture-of-experts (MoE) models that fit in system RAM but overflow GPU memory. Caches active experts on the GPU and shares work with the CPU. | Generation speed on the target CPU and GPU after the cache warms up. |
| [Strata](https://github.com/Niko1221/Strata) | Compare | Qwen3.8-Flash-Next on a Windows or Linux desktop using a model pack sized for its RAM and GPU. | Send an EVY tool call through its local API; time both the first prompt and a follow-up turn. |
| [PolyStrata](https://github.com/simplexai-labs/PolyStrata) | Compare | Try models such as Qwen3.6 using PolyStrata’s second inference engine alongside Strata’s Qwen3.8-Flash-Next engine. | Run the same Qwen3.6 model and EVY prompts with PolyStrata and llama.cpp. Compare tool-call accuracy, response time and peak memory. |
| [Colibrì](https://github.com/JustVugg/colibri) | Compare | Supported MoE models larger than RAM; reads cold experts from NVMe while keeping active ones in RAM or GPU memory. | Put weights on the target drive and compare the first request with a repeat to measure disk-read overhead. |
| [AirLLM](https://github.com/lyogavin/airllm) | Fallback | Offline batch jobs with tiny GPU memory; splits a checkpoint into layers and loads one at a time. Reserve disk space for both the checkpoint and layer files. | Time the initial split and one full answer separately before considering it for chat. |

Replay the same EVY test suite on every runner:

- Give the model a marketplace search tool, ask it to find a skateboard under $100, then ask an unrelated question where it must make no tool call.
- Score the chosen tool, arguments and price limit.
- Record time to first token, time to a complete tool call, peak RAM and peak GPU memory on the target hardware.
- If a longer chat triggers swapping, shorten the context or drop to a smaller quantization, then rerun the accuracy checks.

## Pairing and remote access

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

How does a paired phone reach EVY from outside the home network?

```mermaid
flowchart LR
  Phone -->|"Same Wi-Fi"| Local["mDNS / DNS-SD"]
  Phone -->|"Away from home"| Direct["Direct P2P<br/>Iroh or WireGuard"]
  Direct -->|"Blocked by NAT"| Relay["Public relay fallback"]
  Local --> EVY["Home EVY"]
  Direct --> EVY
  Relay --> EVY
```

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Iroh](https://www.iroh.computer/) | Start here | Dials a device by public key, punches through home routers and falls back to a relay. MIT or Apache-2.0; stable 1.0 since June 2026 with Swift bindings. Natively embeds PKARR for DNS-free endpoint lookup. Public relays are rate-limited with no uptime guarantee. | QR pairing, key revocation, direct-connection rate on mobile networks and a self-hosted relay. |
| [PKARR](https://github.com/Pubky/pkarr) | Complement | MIT protocol that publishes signed DNS-format records under Ed25519 keys (`pk:<pubkey>`) onto the BitTorrent Mainline DHT with zero registrars or DNS fees. Already embedded in Iroh. | Resolve home-box relays, Freenet contract addresses and TUF root pointers with no DNS; needs further research on DHT propagation and freshness. |
| [WireGuard](https://www.wireguard.com/) | Compare | Encrypted tunnel only, with no NAT traversal or key distribution. A home box needs port forwarding or a coordinator, and iOS requires a VPN profile. | Run under Headscale against Iroh, including with a work VPN active. |
| [Headscale](https://headscale.net/stable/) | Complement | Self-hosted coordinator for WireGuard (not a replacement for it) using the open-source Tailscale clients, avoiding Tailscale's proprietary server. The phone runs the Tailscale VPN app. | Pair a phone from outside the home network; log setup steps and whether traffic falls back to a relay. |
| [mDNS](https://www.rfc-editor.org/rfc/rfc6762.html) / [DNS-SD](https://www.rfc-editor.org/rfc/rfc6763.html) | Complement | Local discovery so a phone finds EVY on the same Wi-Fi without typing an IP. iOS prompts for local network permission; browsers cannot use mDNS. | First-run pairing, denied permission and guest Wi-Fi networks. |
| [WebRTC data channels](https://www.rfc-editor.org/rfc/rfc8831.html) | Later | Phase 6 web client P2P channels using STUN for direct paths and TURN as a relay. Needs a signalling server and a public relay. | Reach a home EVY from a browser and measure how often the relay carries traffic. |

Cutting loose from Iroh's hosted infrastructure means running our own public relay. Measure how often direct hole-punching succeeds before committing to one.

## Apps and interfaces

Used in [Phase 2](roadmap.md#phase-2-reusable-skills-and-apps) and [Phase 6](roadmap.md#phase-6-everyday-computing).

Which option produces a usable grocery basket or surf plan with a small local model?

Test screen formats (EVY rows, A2UI, OpenUI, json-render) separately from event transport and service-supplied HTML views. EVY could, for example, expose its own rows as an A2UI UI Catalogue, stream updates over AG-UI or embed a service view with MCP Apps.

```mermaid
flowchart LR
  Screen["Screen format<br/>EVY rows · A2UI · OpenUI · json-render"] -->|"streamed via"| Transport["Event transport<br/>AG-UI · EVY change sync"]
  Service["Service-supplied HTML<br/>MCP Apps"] -->|"sandboxed frame"| Client["EVY client"]
  Transport --> Client
```

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [EVY server-driven UI](../evy/sdui.md) | Compare | EVY's flows, pages and 21 JSON Schema row types, bound to synced records with ordered on-device actions in SwiftUI. Lacks accessibility fields and a model output format so far. | Small-model generation of the same screens as the other formats. |
| [A2UI](https://a2ui.org/) | Compare | Apache-2.0 protocol (1.0 on 11 Nov 2026) with flat components, JSON Pointer bindings, client-registered UI Catalogues and accessibility attributes. React, Lit, Angular, Flutter and SwiftUI renderers are still 0.x; Compose is alpha. | Render EVY rows as an A2UI UI Catalogue in SwiftUI. |
| [OpenUI](https://www.openui.com/) | Compare | MIT line-based UI language (OpenUI Lang 1.0) from Thesys, with a streaming parser and React, Vue, Svelte and Angular renderers. No native iOS or Android renderer. | Token count and validity with a small local model, plus the cost of writing a native renderer. |
| [json-render](https://json-render.dev/) | Compare | Apache-2.0 Vercel Labs format with a root, flat elements, custom UI Catalogue, state bindings, visibility rules and streamed patches. Supports web, React Native and partial SwiftUI. | Same two screens and the effort to map EVY rows. |
| [AG-UI](https://docs.ag-ui.com/introduction) | Complement | MIT 1.0 event protocol over HTTP covering run lifecycle, messages, tool calls, interrupts and state patches. Optional client UI stream from EVY/runtime adapters; carries A2UI or MCP Apps payloads (Swift SDK is community-maintained). Cannot enforce permissions or runtime policy. | Streaming, resuming after an interrupt and reconnecting against EVY's change notifications. Enforce auth and permissions separately in EVY's host contract. |
| [UI SDK](https://ui-sdk.dev/) | Complement | Beta Apache-2.0 web library for focus, selection, popups and drag-and-drop. Not a UI format, third-party integration or native toolkit. | Accessible web controls a model can drive without screenshots. |
| [MCP Apps](https://modelcontextprotocol.io/extensions/apps/overview) | Complement | MCP extension (stable Jan 2026) where a service returns HTML rendered in a sandboxed frame. Web only; can host A2UI inside. | Compare one service screen in an iOS web view against an EVY flow while enforcing sandbox and tool permissions. |
| [OpenBot (CopilotKit)](https://github.com/CopilotKit/OpenBot) | Reference | MIT app template with AG-UI agents and Mac/Windows desktop apps (mobile in early access). Depends on proprietary CopilotKit Intelligence, which requires an account and phones home every 30 days to renew a licence. Neither account-free nor offline. Unrelated to OpenBot (getopenbot) under Agent runtimes. | Study its client UX, approvals and agent switching; do not adopt the stack. |
| [BetterClaw (iOS companion)](https://github.com/BetterClaw-app/betterclaw/) | Reference | AGPL-3.0 OpenClaw companion plugin. | Study pairing, remote actions and context sync; check app licensing separately. |
| [BetterClaw (hosted platform)](https://www.betterclaw.io/) | Reference | Commercial hosted agent service requiring a subscription. | Study onboarding, scheduling and approvals. |
| [Shopify Reflex](https://shopify.engineering/reflex) | Reference | Native architecture separating logic from rendering so screen state is testable. Engineering reference, not a drop-in SDK. | Read for architecture patterns. |

<details>
<summary>How the four screen formats compare</summary>

| Format | Native rendering | Work to test on both example screens |
| --- | --- | --- |
| EVY rows | SwiftUI renderer with bindings and ordered actions. | Small-model generation, accessibility fields, Android rendering and streaming updates. |
| A2UI | Map EVY rows to an A2UI UI Catalogue in SwiftUI. | Bindings, accessibility, ordered actions, navigation and saving a screen for offline use. |
| OpenUI | Prototype the missing native renderers. | Generation accuracy, accessibility and offline replay with the same controls. |
| json-render | Partial SwiftUI support; assess Android separately. | Validation, navigation, accessibility and replay of saved state. |

For each format, render the grocery basket and surf dashboard, run their actions and reopen them offline. Measure the extra work to stream events or host a service view separately.

</details>

See the [A2UI 1.0 announcement](https://developers.googleblog.com/en/a2ui-10-build-delightful-fast-reliable-agentic-experiences/) (11 Nov 2026). The [OpenUI format benchmark](https://www.openui.com/benchmarks/framework) reports fewer failures for OpenUI than A2UI or json-render, but Thesys ran it with its own UI Catalogue and hosted models. Rerun all four on current releases and small local models before picking one.

## Workflows and permissions

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence) and [Phase 2](roadmap.md#phase-2-reusable-skills-and-apps).

Can a booking resume after a crash, charge once and stay within its permissions?

EVY checks a declarative app’s actions against a closed set when you save it. At runtime its [local tool and credential broker](runtime_interface.md#local-tool-and-credential-broker) verifies the pinned tool, checks the action against the user’s request and enforces the applicable grants and budgets. The runtime uses EVY’s ACP handlers for workspace files. Executable jobs get a separate sandbox with scoped inputs.

```mermaid
flowchart LR
  Decl["Declarative EVY app"] --> Gate["EVY broker: verify tool, assess intent, enforce grants"]
  Code["Executable skill or app"] --> Box["Sandbox<br/>Wasmtime · nono · Landlock · Sandbox Runtime"] --> Gate
  Gate --> Store["Durable job store<br/>SQLite · DBOS · Temporal"]
```

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [SQLite](https://sqlite.org/) | Start here | Local job and state store for scheduled skills. | Crash recovery and schema migrations. |
| [DBOS](https://docs.dbos.dev/) | Compare | Library-based durable execution. | Database requirements, crash recovery and dependency weight against a plain SQLite job store. |
| [Wasmtime / WASI](https://docs.wasmtime.dev/security.html) | Compare | Portable WASM runtime exposing only the host capabilities each module is granted. | Compare resource limits and network blocking against containers and OS sandboxes. |
| [NanoClaw](https://github.com/nanocoai/nanoclaw/) | Compare | Container-based agent runner that injects credentials via a gateway. Requires Docker and defaults to Claude through Anthropic's SDK; local models need an add-on. | Filesystem and network limits, Docker overhead and a local model. |
| [IronClaw](https://github.com/nearai/ironclaw) | Compare | Rust runtime with built-in WASM tool isolation and credential injection (full runtime, unlike standalone Wasmtime). | Dynamic tools, endpoint allowlists, crash recovery, database overhead, and how it stops malicious tools and prompt injection. |
| EVY local tool and credential broker | Implement | Agent Vault-style on-device broker for ACP files, sandboxed commands, MCP tools and authenticated requests. Code rules, decision models and LoRA-trained models assess intent (reasoning-blind). Code enforces tool-specific permissions. | With a calendar read grant, read one approved calendar. Refuse an unrelated disclosure even when a separate send grant exists. |
| [Sandbox Runtime](https://github.com/anthropics/sandbox-runtime) | Compare | Apache 2.0 OS-sandbox wrapper (0.0.x, Nov 2026) using Seatbelt on macOS, bubblewrap on Linux and a restricted account on Windows, plus network filtering. | Blocked reads of unrelated files, network denial and startup cost on ARM Linux. |
| [NVIDIA OpenShell](https://docs.nvidia.com/openshell/latest/how-it-works/policies/overview) | Compare | Agent sandbox with filesystem and outbound network policies. | Confirm a skill can read its input, cannot read unrelated files, and loses endpoint access when you revoke network permission mid-task. |
| [nono](https://nono.sh/) | Compare | Sandboxes executable skills with Landlock (Linux) and Seatbelt (macOS), with a proxy that injects credentials on approved requests. | On the ARM Linux board, give a booking skill read-only access to a mock provider; check lookup works, cancellation fails and the skill never sees the test token. |
| [Varlock](https://www.thoughtworks.com/radar/tools/varlock) | Compare | Credential proxy (Radar Vol. 35, Assess) that keeps secrets out of language-model context. | Compare secret injection and audit logs against nono on the ARM board; needs further research. |
| [agentgateway](https://github.com/agentgateway/agentgateway) | Compare | Linux Foundation Apache-2.0 Rust proxy (Radar Vol. 35, Assess) for LLM, MCP, OpenAPI and A2A traffic with spend limits and telemetry. | Measure ARM RAM footprint and test enforcing EVY's local permission grants at the proxy boundary; needs further research. |
| [OpenID AuthZEN](https://openid.net/wg/authzen/specifications/) | Compare | Final (Jan 2026) JSON interface between a policy enforcement point and a policy decision point. | Evaluate only if EVY needs a standard boundary between external skills or gateways and EVY's local permission check; needs further research. |
| [Landlock](https://docs.kernel.org/userspace-api/landlock.html) | Compare | Linux kernel self-sandboxing without extra privileges (files since 5.13, network ports since 6.7). | Check which kernel version the ARM board runs and test a safe fallback when features are absent. |
| [bubblewrap](https://github.com/containers/bubblewrap) | Complement | Linux sandbox under Flatpak and Sandbox Runtime. Sets no policy itself and requires unprivileged user namespaces. | Check kernel and namespace support on the target ARM board. |
| [Temporal](https://docs.temporal.io/workflows) | Compare | Heavyweight durable workflow engine with timers and recovery. Deterministic orchestration still requires idempotent side effects. | Reach for this only if SQLite cannot recover or coordinate jobs; avoid requiring a separate server on a small device. |
| [Restate](https://restate.dev/) | Compare | Durable async workflow runtime (Radar Vol. 35, Trial) with human-in-the-loop checkpoints. MIT SDKs, but its server is BSL-licensed. | Check redistribution terms against GPL-3.0-only before considering; prefer plain SQLite on small hardware. |
| [Quint](https://quint.sh/) / [TLA+](https://lamport.azurewebsites.net/tla/tla.html) | Complement | Formal specification tools (Radar Vol. 35, Assess) that coding agents can use to model-check async state machines before implementation. | Model EVY's async booking, double-charge recovery and offline listing-edit state machines; needs further research. |
| [BetterClaw (workflow enforcement)](https://github.com/jfan22/BetterClaw) | Reference | Early Apache 2.0 layer that compiles instructions into workflow graphs and gates tool calls. Documented for OpenClaw and Cowork; Hermes on the roadmap. | Trigger a tool call outside the approved graph and check whether BetterClaw blocks and logs it. |
| [CapScope](https://arxiv.org/abs/2609.08371) | Reference | Capability-scoped harness paper built on Pi (Sep 2026). Separates per-principal tool capabilities from model context. | Study its Pi hook layout and benchmark suite for EVY's broker tests. |
| [CaMeL](https://arxiv.org/abs/2503.18813) | Reference | DeepMind paper (2025) separating control flow from data and checking tool calls with deterministic code policies outside the model. | Reference for deterministic policy checks and prompt-injection test cases. |
| [From Approval to Abuse](https://arxiv.org/abs/2610.22987) | Reference | Paper (Oct 2026) showing how untrusted input steers coding agents into proposing broad persistent allow-rules. | Confirms why EVY authors every permission prompt itself and blocks agent-proposed scope changes. |
| [Personal agents need a new kind of harness](https://kirahowe.com/2026/oct/23/agent-authority-and-context) | Reference | Kira Howe essay (Oct 2026) on why personal agents need a host-mediated typed-tool broker instead of direct shell access. | Reference for EVY's broker-first design and approval prompt clarity. |

### Credential brokers to evaluate

EVY will implement the local tool and credential broker. These projects offer designs to reuse and components to evaluate behind its interface.

| Project | Potential use in EVY | Evaluation on the target device |
| --- | --- | --- |
| [Infisical Agent Vault](https://infisical.com/docs/documentation/platform/agent-vault/overview) | Study how a time-limited session restricts HTTP methods, paths and MCP tools, and how the proxy attaches a credential to an approved request. The integrated product has [separate pricing](https://infisical.com/pricing). Upstream recommends it for new deployments and retains the [original standalone broker](https://github.com/Infisical/agent-vault) as an open-source reference. | Grant a run read access to one API route. Verify that a write is refused and that revoking the session cuts off the next read. |
| [Phase Community and Agents Relay](https://phase.dev/) | Evaluate Phase as a self-hosted credential store and its relay for outbound calls. The [free self-hosted edition](https://phase.dev/pricing/) lists Agents Relay and service accounts. Custom roles and network access policies are paid features. | Test which host, method and path restrictions the free relay can enforce. With a local mock API, check disconnected startup, confirm the worker never receives the key and measure peak RAM on the 512 MB target. |

## Searching the skill and app catalogues

Used in [Phase 2](roadmap.md#phase-2-reusable-skills-and-apps).

Can EVY find the right skill or app among 100,000 catalogue entries on a small device, and add an entry without retraining anything?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [SQLite FTS5](https://sqlite.org/fts5.html) | Start here | Built-in SQLite full-text search with relevance ranking. | 100,000 synthetic entries on a low-memory ARM board: recall on sample intents, insert speed, index size, query latency and RAM. |
| [sqlite-vec](https://github.com/asg017/sqlite-vec) | Compare | Vector search extension for SQLite (MIT or Apache 2.0). Pre-1.0 with no commits since May 2026, so maintenance is a real risk. | 100,000 vectors alone and paired with FTS5, plus ARM builds. |
| [all-MiniLM-L6-v2](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2) | Compare | Small 23M-parameter Apache 2.0 embedding model (2022) limited to short inputs. | Use as the size floor; compare recall, storage and embedding time against EmbeddingGemma 2. |
| [EmbeddingGemma 2](https://huggingface.co/google/embeddinggemma-2) | Complement | Apache 2.0 embedding model (September 2026, 270M text parameters) for generating sqlite-vec vectors. | Embedding time per entry on ARM and recall gain over FTS5 alone. |
| [Hybrid search with SQLite](https://alexgarcia.xyz/blog/2024/sqlite-vec-hybrid-search/) | Reference | Worked example (October 2024) merging FTS5 and sqlite-vec results. | Use it to structure text-only, vector-only and hybrid runs on the same dataset. |

## Publishing skills and apps

Used in [Phase 2](roadmap.md#phase-2-reusable-skills-and-apps).

[Tool verification](phase_2.md#tool-verification) defines how EVY accepts preset, automatically verified, user-reviewed and community-reviewed tool releases. Evaluate catalogue signatures and revocations against those paths.

Can EVY publish an app definition to the app catalogue by default, honour a request to keep one private and keep credentials and personal data out of every release? Verify downloads and revocation from a second user's device.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Agent Skills](https://agentskills.io/specification) | Start here | Open SKILL.md format (Apache 2.0, moving to the Linux Foundation) that Hermes Agent, OpenClaw and Pi all read. Defines name and description only, not versions, hashes or signatures. | Validate skills and store version metadata in the skill catalogue. |
| [minisign](https://jedisct1.github.io/minisign/) | Start here | Server-free, account-free file signing (ISC licence). | Pin a contributor key, recover from a lost key, and reject an older release even when validly signed. |
| [Gitleaks](https://github.com/gitleaks/gitleaks) | Start here | MIT secret scanner for files and git history. The author now ships security patches only. | Scan a skill or app before publishing, count false positives on examples and confirm it blocks a planted key. |
| [OpenSpec](https://openspec.dev/) | Complement | Markdown workflow for contributors and coding agents to propose behaviour changes, review scenarios and verify implementations before archiving. | Try it on private app publishing. Write the expected outcome on a second user's device, turn it into an end-to-end test and see if review catches an accidental public listing. |
| [The Update Framework](https://theupdateframework.io/) | Compare | CNCF Graduated spec (v1.0.37, Oct 2026) for signed catalogue metadata with monotonic versions, freshness windows, threshold root rotation and revocation, defeating rollback, freeze and mix-and-match attacks. Requires one online key. | Sign both catalogues and test revoking a bad release and rejecting stale mirrors. |
| [Sigstore](https://www.sigstore.dev/) / [Cosign](https://docs.sigstore.dev/cosign/verifying/verify/) | Compare | Release signing via OpenID Connect and Sigstore's public services, or with a self-managed key. | For keyless signing, confirm a second device accepts the expected signer and issuer, rejects a tampered archive and rejects a valid signature from another publisher. Keep code review and secret scanning. |
| [Betterleaks](https://github.com/betterleaks/betterleaks) | Compare | MIT secret scanner from the Gitleaks maintainers, at release candidate. | Run alongside Gitleaks on the same sample files; count missed secrets and false alarms. Disable live secret checks during automated review. |
| [MCP Registry](https://modelcontextprotocol.io/registry/about) | Reference | Official MCP server registry (LF AAIF, preview as of Nov 2026) with name-ownership checks, Server Cards (`SEP-2127`) and deletion tombstones (`updated_since`, `include_deleted`). | Study its record fields, deletion tombstones and name verification for our catalogues; do not depend on it. |
| [Agent Package Manager](https://www.thoughtworks.com/radar/tools/agent-package-manager) / [Agent Plugins](https://www.thoughtworks.com/radar/platforms/agent-plugins) | Reference | Radar Vol. 35 (Trial / Assess) packaging patterns using lockfiles and SBOMs for agent skills and plugins. | Study lockfile and SBOM structure alongside TUF for Phase 2 skill distribution; needs further research. |

Scanners are not enough. [Unit 42 (June 2026)](https://unit42.paloaltonetworks.com/openclaw-ai-supply-chain-risk/) found five malicious skills in OpenClaw's public registry that passed its scanners. Test how EVY contains skills that pass a scanner, not only ones that trip it.

## Service connectors and commerce

Used in [Phase 3](roadmap.md#phase-3-connected-services) and [Phase 4](roadmap.md#phase-4-people-and-markets).

Can one app complete the same task with two independent providers? A marketplace is a likely first service. For rides, compare quotes, book with the chosen company and handle cancellation.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [OpenAPI](https://spec.openapis.org/oas/latest.html) | Start here | HTTP API spec; v3.2.1 (10 Sep 2026). | Import documented APIs while keeping 3.0/3.1 support; validate inputs and outputs, version operations and preserve provider-specific features. |
| [MCP](https://modelcontextprotocol.io/specification/2026-07-28) | Start here | Tool discovery and invocation spec (2026-07-28 revision under Linux Foundation AAIF, transitioning MIT to Apache-2.0) with a stateless core and durable polling Tasks. Use a separate schema for commerce. | Put a thin MCP facade over the EVY gateway; test durable Tasks behind NAT, backwards compatibility, authorisation and untrusted tool output. |
| [Arazzo](https://spec.openapis.org/arazzo/latest.html) | Start here | OpenAPI Initiative workflow format (v1.1.0, 17 May 2026; adds AsyncAPI event sources) for ordered API steps, inputs, success checks and outputs. | Save a quote-and-book connector as a workflow, replay it without a model and detect upstream API breakage. |
| [WebMCP](https://github.com/webmachinelearning/webmcp) | Compare | Structured in-page tools (`document.modelContext`); Chrome and Edge run origin trials and Shopify enabled it by default (Oct 2026), but WebKit formally opposes it and Mozilla is neutral ([implementation status](https://github.com/webmachinelearning/webmcp/blob/main/implementation-status.md)). Does not replace a backend connector. | Test participating sites without relying on cross-browser support. |
| [Universal Commerce Protocol (UCP)](https://ucp.dev/) | Start here | Open commerce standard for catalogue search, item lookup, cart, checkout and orders. EVY can shop with participating providers in Phase 3. In Phase 4, external shopping apps can discover listings that EVY sellers choose to share. | Test provider checkout and order status from behind home NAT. For incoming discovery, try an HTTPS bridge that advertises [UCP catalogue search and lookup](https://ucp.dev/2026-08-25/specification/shopping/catalog/) at the business profile (`/.well-known/ucp`) and serves verified public listings while sellers are offline. Measure how quickly signed edits and withdrawals appear. |
| [ACP (Agentic Commerce Protocol)](https://www.agenticcommerce.dev/) | Compare | Apache-2.0 retail checkout spec (`2026-04-17`) adding Cart and a push Feed API (`POST /feeds`, needing an inbound endpoint). Distinct from Zed/JetBrains ACP under Agent runtimes. Retail-only; OpenAI stepped back from standalone ChatGPT Instant Checkout in March 2026. See [commerce protocol comparison](https://cartforagents.com/guides/agentic-commerce-protocols). | Merchant-of-record flow, order status and delegated payment with a willing merchant. |
| [Poppy (Personal Agent Protocol)](https://personalagentprotocol.org/docs/1.0/spec) | Compare | Apache-2.0 vertical-agnostic pre-purchase protocol (identity, OAuth `Poppy-Session` and revisioned `Operations` approvals with expiry and at-most-once execution; no payments extension yet). Sierra [released 1.0](https://sierra.ai/blog/releasing-poppy) on 13 Nov 2026 and reports a Shopify merchant rollout; expects an HTTPS OAuth `client_id` metadata URL. | Find participating businesses and permitted routes; test real access, consent, scope and home-box NAT handling; needs further research. |
| [Arazzo Runner](https://github.com/jentic/arazzo-engine) | Compare | Apache-2.0 Python Arazzo runner. Pre-1.0 with no commits since June 2026. | Compare against Respect on model-free replay, credential injection and maintenance. |
| [OAuth 2.0](https://www.rfc-editor.org/info/rfc6749/) / [DPoP](https://datatracker.ietf.org/doc/rfc9449/) | Complement | Delegated authorisation instead of shared passwords. Follow [RFC 9700](https://www.rfc-editor.org/info/rfc9700/), OAuth 2.1 drafts, DPoP (`RFC 9449`) and FAPI 2.0 (Final 2025) where supported. | Scopes, PKCE, sender-constrained tokens, token storage and revocation. |
| [AP2](https://ap2-protocol.org/) | Complement | Candidate protocol (`v0.2.0`, donated to the FIDO Alliance in Apr 2026 alongside Mastercard/Google Verifiable Intent) for linked SD-JWT Checkout and Payment Mandates alongside EVY's transaction log. A separate payment provider moves the money; verify post-donation FIDO spec licence before vendoring. | Consent expiry, Passkey signing, dispute evidence and provider support; needs further research. |
| [Redocly Respect](https://redocly.com/docs/cli/commands/respect) | Complement | MIT CLI that executes Arazzo workflows against live endpoints and checks success criteria. | Run 1.1 files against a provider sandbox and measure RAM on a low-memory ARM board. |
| [OpenRPC](https://spec.open-rpc.org/) | Complement | Interface spec for JSON-RPC 2.0 (v1.4.1, Feb 2026), which EVY's gateway uses. Arazzo cannot reference it. | Generate a spec from the gateway's methods and validate requests and replies against it. |
| [Open Data Contract Standard (ODCS)](https://bitol.io/odcs/) | Complement | Bitol Apache-2.0 v3.2.0 YAML contract (Radar Vol. 35, Adopt) defining field meanings, feed ownership, quality rules and refresh schedules. | Test whether it adds useful guarantees to a marketplace feed using EVY's item schema for field definitions. |
| [Schema.org](https://schema.org/) | Complement | v30.1 (`CC BY-SA 3.0`) structured markup for products, offers and actions. Static discovery only. | Parse merchant pages for structured prices, hours and availability before falling back to browser workflows. |
| [Playwright](https://playwright.dev/) | Fallback | Phase 3 browser automation fallback when no structured API exists. | Use only where the provider permits automation. |
| [Appium](https://appium.io/) | Fallback | Phase 3 mobile UI fallback when no other permitted route works. | Run on a supported device with the provider's permission. |

### Vertical booking and domain protocols

Many non-retail verticals already have open standards covering full discovery, quoting, booking and cancellation loops. All of these need further research on local provider adoption and licensing before EVY builds connectors.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [TOMP-API v2.0](https://github.com/TOMP-WG/TOMP-API) | Compare | Apache-2.0 Mobility-as-a-Service API (50+ orgs across EU, Australia and US) covering offers, pre-sales, purchase, trip execution, support and after-sales redress. Support module uses callbacks. | Run an offer-to-booking test against a willing mobility operator and check callback handling behind NAT. |
| [OSDM](https://github.com/UnionInternationalCheminsdeFer/OSDM) | Compare | Apache-2.0 UIC rail and multimodal booking standard (`IRS 90918-10`) covering fares, reservations, ticketing and after-sales. | Check sandbox availability and cross-operator ticketing flows. |
| [OpenActive Open Booking API](https://openactive.io/open-booking-api/EditorsDraft/1.0CR3/) | Compare | W3C-licensed local activities booking spec (`1.0 CR3`) with `C1`/`C2`/`B` leases, dynamic intake forms and a NAT-friendly broker-polled `Orders` feed. Live adoption is UK-heavy. | Test lease holds, intake forms and polled order sync; check non-UK provider support. |
| [OCTO](https://docs.octo.travel/octo-api-core/bookings) | Compare | Capability-negotiated REST API for tours and attractions with `ON_HOLD` expiry, confirmation and cancellation (NAT-friendly). Verify exact SPDX licence on `octotravel/openapi` before vendoring. | Test hold extension and cancellation against a sandbox operator. |
| [OpenDelivery v2](https://docs.opendelivery.com.br/en/reference/) | Compare | Apache-2.0 local food delivery standard (`v1.7.1` / `v2.0.0-rc`) with `/.well-known` discovery, menus, order lifecycle, tracking, problem resolution and a polling mode (LATAM-heavy). | Test polling-mode order sync and problem resolution; check adoption outside LATAM. |
| [OCPI v2.3.0](https://evroaming.org/ocpi/) | Compare | EV charging roaming standard (Locations, Tariffs, Tokens, Commands, Sessions, CDRs, Booking; entering CENELEC). Server-to-server HTTPS; GitHub lists licence as `Other` (OCPI 3.0 draft is contributor-gated), so verify licence before vendoring. | Check whether an EVY home box needs a relay or can connect via a user's mobility service provider. |
| [DCSA Booking API v2](https://api.swaggerhub.com/apis/dcsaorg/DCSA_BKG/2.0.0) | Compare | Apache-2.0 container freight booking spec with optional `GET` polling. | Study async polling patterns; adopt only if freight becomes a target domain. |
| [GBFS](https://gbfs.org/documentation/reference/) / [GTFS](https://gtfs.org/) / [NeTEx / SIRI](https://www.transmodel-cen.eu/) / [MDS](https://github.com/openmobilityfoundation/mobility-data-specification) | Complement | Read-only shared-mobility, transit timetable/realtime and city-regulation feeds (`GBFS v3.1`, `GTFS`/`GTFS-RT`, `GOFS`, `OJP`, `MDS v2.1`). | Pair with booking APIs (or local route checks like Grandma's train trackwork notice) for read-only discovery. |
| [Eclipse Dataspace Protocol (DSP) 2025-1](https://github.com/eclipse-dataspace-protocol-base/DataspaceProtocol/) | Reference | Apache-2.0 sovereign data-exchange spec (Catena-X / EU Data Spaces) running DCAT Catalog, ODRL Contract Negotiation and Transfer Process. Validates JSON-LD 1.1 payloads against normative plain JSON Schemas; server-to-server. | Study its dual JSON-LD + plain JSON Schema design for interoperability without forcing JSON-LD internally. |
| [OASIS UBL 2.5](https://docs.oasis-open.org/ubl/UBL-2.5.html) / [Peppol AS4](https://docs.peppol.eu/edelivery/) / [GS1 EPCIS 2.0 & WebVoc](https://github.com/gs1/WebVoc) / [IATA ONE Record](https://github.com/IATA-Cargo/ONE-Record) / [HL7 FHIR R5](http://www.hl7.org/fhiR/servicerequest.html) | Reference | Established enterprise EDI (`UBL 2.5` royalty-free Aug 2026), supply-chain visibility (`GS1` Apache-2.0, `ONE Record` MIT) and clinical scheduling (`FHIR R5`) standards. Too heavy or server-bound for EVY's core. | Reference domain field models when building vertical connectors. |
| [Australian Consumer Data Right (CDR)](https://www.cdr.gov.au/) | Restricted | Live read-only banking, energy and non-bank lending in Australia behind ACCC accreditation. CDR Action Initiation (write access) remains dormant as of November 2026 with zero action types designated. | Track Action Initiation policy updates; do not rely on CDR for write actions today. |

### Request signing, receipts and agent authentication

To keep outbound requests tamper-evident and ready for post-quantum migration (Radar Vol. 35 moved NIST `ML-KEM` and `ML-DSA` to Adopt), we plan to evaluate standards-track HTTP signing rather than custom signature schemes. This area still needs further research and testing.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [IETF RFC 9421](https://www.rfc-editor.org/info/rfc9421/) + [RFC 9530](https://www.rfc-editor.org/info/rfc9530/) | Start here | Proposed Standard HTTP Message Signatures (`ed25519` built in; crypto-agile for NIST `ML-DSA`) plus `Content-Digest` (`sha-256`/`sha-512`). Covers `@method`, `@authority`, `@path` and `@status`, and binds synchronous Acks to requests via §2.4 `;req`. Used by Web Bot Auth, UCP, Open Payments and WIMSE. | Sign requests and verify chained `;req` receipts between an EVY client and mock provider; test algorithm rotation. |
| [IETF Web Bot Auth](https://datatracker.ietf.org/wg/webbotauth/about/) | Compare | Active IETF WG draft (`draft-ietf-webbotauth-httpsig-protocol-01`, Oct 2026) authenticating HTTP agents via `RFC 9421` and `/.well-known/http-message-signatures-directory`. | Track draft stability and test key discovery without locking a home box to a public domain. |
| [IETF WIMSE](https://datatracker.ietf.org/wg/wimse/about/) / [SPIFFE / SPIRE](https://spiffe.io/) | Complement | Workload and agent identity specs (`draft-ietf-wimse-http-signature-08`, `draft-ietf-wimse-aims-01`; SPIRE is Apache-2.0) for multi-hop delegation. | Evaluate only if EVY delegates tasks across multiple remote services; needs further research. |
| [IETF SCITT](https://datatracker.ietf.org/wg/scitt/about/) | Later | `RFC 9942`, `9943` and `9995` (mid-2026; `SCRAPI` in RFC Editor Queue) for transparency-log COSE receipts. | Evaluate if EVY needs third-party tamper-evident audit logs for high-value bookings. |
| [Visa TAP](https://developer.visa.com/) | Restricted | Agent authentication built on `RFC 9421` under proprietary Visa Product Terms; uses Visa's directory and omits `Signature-Agent`, so it is not yet wire-compatible with Web Bot Auth. | Do not build on proprietary terms; wait for convergence on IETF Web Bot Auth. |

Candidate Phase 3 approach (needs further research): route through EVY's local permission check (or an `OpenID AuthZEN` / `agentgateway` boundary), prefer zero-LLM `OpenAPI + Arazzo 1.1` workflows, add `UCP v2026-08-25` and permissive vertical adapters (`TOMP-API`, `OSDM`, `OCTO`, `OpenActive`, `OpenDelivery`) where providers participate, fall back to stateless `MCP` / `A2A`, and sign requests with crypto-agile `RFC 9421` + `RFC 9530`.

### Comparing contracts for a marketplace connector

```mermaid
flowchart LR
  Client["EVY client"] -->|"OpenRPC: gateway methods"| Gateway["EVY JSON-RPC gateway"]
  Agent["Agent"] -->|"MCP: tool discovery and calls"| Gateway
  Gateway -->|"Arazzo: search, then fetch details"| API["Provider HTTP API<br/>OpenAPI"]
  API -.->|"ODCS: feed owner, refresh rate, quality rules"| Gateway
```

Run a two-provider trial using the canonical fields in the [marketplace item schema](../../services/marketplace/src/schema/item.schema.json):

- Declare a refresh interval and require unique listing IDs for each feed.
- Validate both contracts against Bitol's published JSON Schema, then run their checks on sample feeds.
- Include one stale feed and one with duplicate IDs. Both return valid HTTP and JSON while violating their data contracts.

## Payments

Used in [Phase 3](roadmap.md#phase-3-connected-services) and [Phase 4](roadmap.md#phase-4-people-and-markets).

Can a buyer pay a seller once through whichever provider either side chose, seeing fees and refund terms before approving?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Stripe Connect](https://docs.stripe.com/connect) | Start here | EVY's current payment provider. Every Stripe platform holds a long-lived secret key, and some charge types leave the platform liable for disputes. | Charges where the seller's own Stripe account receives the funds and pays Stripe fees, with zero fee to EVY. |
| [PayTo](https://www.auspayplus.com.au/solutions/payto) | Compare | Australian bank-app payment approval (NPP API Framework v5.0 / ISO 20022) using PayID to identify an account. | Payments, refunds and dispute handling through a participating provider. |
| [Open Payments](https://openpayments.dev/) | Compare | Open API standard (Apache-2.0, v1.5.1, Nov 2026; Rafiki recognised as a Digital Public Good in Sep 2026) using GNAP (`RFC 9635`) and `RFC 9421` where each party keeps its own account provider and grants carry amount and time caps. | Find participating account providers; test grant caps and revocation between them. |
| [x402 v2](https://github.com/x402-foundation/x402) | Compare | Linux Foundation Apache-2.0 HTTP 402 payment rail (~$24M / 75M tx over 30 days as of Oct 2026) with `upto` metered auth and `PipRail` self-custody. Works behind home NAT with zero accounts. | Metered API or compute calls from a home box, spend caps and receipt verification; needs further research. |
| [MPP (Machine Payments Protocol)](https://tempo.com/learn/mpp-vs-x402/) | Compare | Stripe and Tempo HTTP 402 spec (`draft-httpauth-payment-01`) supporting one-time, escrowed session and recurring subscription intents across cards, stablecoins and Lightning. NAT-friendly; verify `tempoxyz/mpp-specs` SPDX licence before vendoring. | Compare session escrow and fiat/card support against x402 and L402; needs further research. |
| [L402](https://l402.tech/) | Compare | MIT / CC0 (`bLIP-0026`) Lightning HTTP 402 rail with zero accounts or DNS. | Metered micropayments from behind home NAT; needs further research. |
| [Ant AMP](https://github.com/OrcaQubits/awesome-agentic-commerce) | Compare | Apache-2.0 agent payment protocol live across Alipay+ wallets in Asia (Sep 2026). | Track regional adoption outside Asia; low priority for Australian first tests. |
| [W3C Secure Payment Confirmation (SPC)](https://www.w3.org/TR/secure-payment-confirmation/) | Complement | W3C Candidate Recommendation Draft (24 Nov 2026) for WebAuthn-backed payment consent. WebKit position is still open. | Test cryptographic buyer approval alongside Passkeys and `AP2 v0.2` mandates; needs further research. |
| [ISO 20022](https://www.iso20022.org/) / [BIS Project Nexus](https://www.bis.org/about/bisih/topics/fmis/nexus.htm) | Reference | Bank-to-bank payment, cancellation and return messages (`pain.009`, `camt.056`, `pacs.004`) and a 2027 multilateral instant-payment hub. | Reference standard status and return codes across bank rails. |
| [MAS Purpose Bound Money (PBM)](https://github.com/PurposeBoundMoney/PBM) | Reference | Apache-2.0 programmable spend-constraint wrapper (`IPBMRC1`/`PBMRC2`) with a Nov 2026 AI-agent workstream. | Study conditional release patterns alongside `AP2` for escrow-like guarantees; needs further research. |
| [ERC-792 / Kleros V2](https://docs.kleros.io/developers/arbitrable-apps/erc-792) / [ISO 32122:2025](https://www.iso.org/standard/84834.html) | Reference | Dispute-arbitration gap: `ERC-792` (MIT) is EVM-only, `ISO 32122:2025` sets online dispute principles with zero wire schemas, and card-network Ethoca/Verifi APIs are proprietary. | Open research area: no open, rail-agnostic HTTP dispute-arbitration standard exists yet. |
| [Stripe shared payment tokens](https://docs.stripe.com/agentic-commerce/concepts/shared-payment-tokens) | Restricted | Scoped, revocable assistant payment token used by ACP. Preview only, unavailable in Australia, and requires Stripe on both sides. | Track general availability; unusable for Australian tests today. |

Compare how AP2 (and SPC) record payment approval against how the chosen provider authorises, captures and refunds a charge. Confirm both sides can use their own providers and see every fee before confirming.

## Calendars

Used in [Phase 4](roadmap.md#phase-4-people-and-markets).

Can two people find a time that suits both without seeing each other's calendar entries, and stop sharing later?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [iCalendar free/busy](https://www.rfc-editor.org/info/rfc5546/) | Start here | Standard `VFREEBUSY` busy-time object with request/reply messages that can travel over email. | Work out busy periods locally and send only those to the other person's EVY. Check recurring events, time zones, expiry and revocation. |
| [JMAP for Calendars](https://datatracker.ietf.org/doc/draft-ietf-jmap-calendars/) | Compare | JSON calendar API with a busy-period query; approved, not yet published as an RFC. | Compare permissions, payload size and client support against CalDAV. |
| [CalDAV](https://www.rfc-editor.org/rfc/rfc4791/) | Complement | Standard protocol for reading the user's own calendar with server-side busy-time queries. | Read-only credentials, revocation, and verifying responses strip event titles and locations. |
| [Radicale](https://radicale.org/v3.html) / [Baïkal](https://github.com/sabre-io/Baikal) | Complement | Self-hostable GPL-3.0 test calendar servers. Radicale offers a free/busy-only permission but implements only part of the scheduling standard. | Run two users end to end and revoke access. |
| [Google Calendar](https://developers.google.com/workspace/calendar/api/v3/reference/freebusy/query) / [Microsoft Graph](https://learn.microsoft.com/en-us/graph/api/calendar-getschedule?view=graph-rest-1.0) | Restricted | Proprietary busy-time endpoints. Google caps unverified apps at 100 new users unless users register their own; Microsoft excludes personal accounts and can return event subjects. | Per-user setup and inspecting every field returned. |

## Identity and listings

Used in [Phase 4](roadmap.md#phase-4-people-and-markets).

Can two independently built apps read the same seller's listing? Separately, can a driver prove eligibility without exposing their ID document, and can someone who loses a phone recover both account access and encrypted backup keys?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Freenet](https://freenet.org/) | Start here | P2P network (Nov 2026 whitepaper) hosting shared state without a central server, governed by replicated WebAssembly contracts with join-semilattice merges and local Ed25519 delegates (`freenet-core` is AGPL-3.0; `freenet-stdlib` is LGPL, and HTTP/WebSocket usage avoids AGPL). | Read a published listing while the seller is offline. Verify the owner’s signature on edits and withdrawals, reject stale revisions, enforce withdrawal tombstones and measure node footprint. Test abuse handling and owner key recovery. Compare discovery against Nostr Open Markets and signed JSON over HTTPS. |
| [OpenID4VP](https://openid.net/specs/openid-4-verifiable-presentations-1_0.html) / [OpenID4VCI](https://openid.net/specs/openid-4-verifiable-credential-issuance-1_0.html) / [HAIP 1.0](https://openid.net/specs/openid4vc-high-assurance-interoperability-profile-1_0.html) | Start here | Final 2025 standards for presenting and issuing verifiable credentials, alongside the [W3C Digital Credentials API](https://w3c-fedid.github.io/digital-credentials/) (WD Sep 2026). | Present a single claim ("licence valid"), prove holder ownership and choose trusted issuers. |
| [W3C Bitstring Status List v1.0](https://www.w3.org/TR/vc-bitstring-status-list/) / [IETF Token Status List](https://datatracker.ietf.org/doc/draft-ietf-oauth-status-list/) | Start here | W3C Recommendation (May 2025) and IETF draft in the RFC Editor Queue (Jun 2026) providing herd-private revocation lists (>=131,072 credentials per compressed bitstring) so issuers cannot track who verifies a user's credential. | Verify offline revocation checks on cached bitstrings and measure update size on mobile. |
| [Passkeys (WebAuthn)](https://www.w3.org/TR/webauthn-3/) | Start here | W3C Recommendation (August 2026). The authenticator handles the sign-in key and EVY verifies its assertions with the public key. A listing signature separately covers the published record and revision. | Pair a replacement phone after a loss, sign in on a second device and unlock a local encrypted backup. |
| [Nostr Open Markets Protocol](https://documentation.openmarkets.pub/) | Compare | MIT spec (with GPL-3.0 merchant portal) splitting public `NIP-99` (`kind:30402`) listings from private encrypted orders (`Gamma Markets` over `NIP-17/59`). DNS-free and NAT-friendly over outbound WebSocket relays; note older `NIP-15` and `NIP-90` specs are officially `unrecommended`. | Publish and discover a secondhand item across two relays without a public server; test as an optional bridge for Freenet listings; needs further research. |
| [Valueflows](https://codeberg.org/valueflows/valueflows) / [FEP-0837](http://fep.swf.pub/fep/0837/fep-0837.html) | Compare | `CC BY-SA 4.0` (GPL-3.0 compatible) domain-neutral economic ontology (`Intent`, `Proposal`, `Commitment`, `Agreement`, `EconomicEvent`), implemented over Holochain (`hREA`) and ActivityPub (`FEP-0837`, `CC0`). | Check whether Valueflows concepts map cleanly onto EVY marketplace listings and swaps without heavy RDF baggage; needs further research. |
| ISO mobile driving licence | Compare | ISO/IEC 18013-5 & TS 18013-7:2025 mobile driving licence standards. [Multipaz](https://github.com/openwallet-foundation/multipaz) (`v0.101.0`, verify exact SPDX licence file before vendoring) implements mdoc alongside SD-JWT VC and OpenID4VP 1.0 on iOS. Australian issuer support is unverified. | In-person and online verification checks. |
| [x401](https://github.com/proof/x401/blob/main/spec.md) | Compare | Apache-2.0 early draft binding `OpenID4VP`/DCQL credential proofs directly to HTTP headers, separate from HTTP 402 payments. | Track maturity and test proving age or licence eligibility on an HTTP API call; needs further research. |
| [KERI v1.1 / ACDC v1.1](https://trustoverip.org/wp-content/uploads/KERI-V1.1-2026-01-21.pdf) | Compare | Self-certifying identifiers with cryptographic Key Event Logs and pre-rotation without DNS or a central root (Jan 2026, ToIP/LFDT; verify SPDX licence before vendoring). | Evaluate only if EVY needs multi-hop key rotation and delegated recovery beyond simpler exportable/rotatable keys; needs further research. |
| [OpenID Federation 1.0 / 1.1](https://openid.net/openid-federation-1-0-final-specification-approved/) / [did:webvh v1.0](https://identity.foundation/didwebvh/v1.0/) / [ToIP TRQP v2.0](https://trustoverip.github.io/tswg-trust-registry-protocol/approved/) | Compare | Ratified DNS-anchored trust registries (`/.well-known/openid-federation`, verifiable DID logs, trust-registry queries) alongside OASIS SMP 2.0 and ETSI TRAIN. | Evaluate only for verifying institutional issuers (such as government ID authorities), while keeping EVY's own P2P nodes DNS-free; needs further research. |
| [AT Protocol Signed Repositories](https://datatracker.ietf.org/doc/html/draft-holmgren-at-repository) / [Veilid DHT](https://veilid.gitlab.io/developer-book/concepts/dht.html) / [IPNS](https://specs.ipfs.tech/ipns/ipns-record/) | Compare | Signed monotonic mutable state without public web crawlers (`ATProto` MST repos MIT/Apache-2.0, `Veilid` MPL-2.0 with max-seqnum tombstones, `IPNS` `uint64` sequence). Note `did:plc` still relies on a central directory server. | Compare revision conflict handling, tombstone semantics and ARM footprint against Freenet; needs further research. |
| [SLIP-39](https://github.com/satoshilabs/slips/blob/master/slip-0039.md) | Compare | Splits a secret into word-list shares held by trusted guardians. | Split a device backup key across guardians, recover with threshold shares and no server, lose a share and test collusion. |
| [W3C Verifiable Credentials](https://www.w3.org/TR/vc-data-model-2.0/) | Complement | 2.0 W3C Recommendation (May 2025); see the [overview](https://www.w3.org/TR/vc-overview/) for the data model. | Check which claims trusted issuers sign and which a holder can disclose individually; compare against SD-JWT VC and mobile driving licences over OpenID4VP. |
| [A2A](https://a2a-protocol.org/) | Complement | Apache-2.0 agent-to-agent discovery and delegated tasks ([v1.0.1](https://github.com/a2aproject/A2A/releases), LF AAIF Aug 2026; absorbed IBM ACP and superseded AGNTCY `acp-spec`) with JWS-signed Agent Cards and NAT-friendly SSE/polling. Used for opaque remote delegation across trust boundaries, not EVY's internal runtime control plane; keep deterministic APIs for predictable transactions. | Interoperability, async updates and cancellation across independent agents. |
| [SD-JWT VC](https://datatracker.ietf.org/doc/draft-ietf-oauth-sd-jwt-vc/) | Complement | Selective-disclosure credential format built on `RFC 9901` SD-JWT (IESG evaluation as of Nov 2026); check the [draft status](https://datatracker.ietf.org/doc/draft-ietf-oauth-sd-jwt-vc/) before pinning a version. | Disclose only "licence valid", check revocation via Token Status List and verify issuer keys. |
| [FIDO Credential Exchange](https://fidoalliance.org/specs/cx/cxf-v1.0-ps-20250814.html) | Complement | 2025 standard for moving passkeys between managers; supported on iOS 26+. | Export and import a passkey between two credential managers. |
| [tbDEX](https://github.com/TBD54566975/tbdex/blob/main/specs/protocol/README.md) | Reference | Apache-2.0 bilateral quote/order/close protocol (archived Oct 2024 after TBD wound down). Uses salted hashes in signed `data` paired with unsigned `privateData`. | Borrow the salted-hash `privateData` pattern so pickup addresses and PII can be deleted after handover without breaking signed receipts; needs further research. |
| [STAC v1.1](https://docs.ogc.org/cs/25-004/25-004.html) / [W3C DCAT 3](https://www.w3.org/TR/vocab-dcat-3/) / [OAI-PMH](https://www.openarchives.org/OAI/openarchivesprotocol.html) / [RFC 6721](https://www.rfc-editor.org/rfc/rfc6721.html) | Reference | Static JSON catalogue (`STAC` CC BY 4.0, `DCAT 3`) and positive deletion-tombstone (`OAI-PMH`, `RFC 6721`, ActivityStreams `Tombstone`) specs. | Reference catalogue layout and positive withdrawal tombstones for EVY's Freenet contract design. |
| [AGNTCY ADS](https://github.com/agntcy/dir) / [MIT NandaIndex](https://www.media.mit.edu/articles/nandaindex-making-ai-agents-discoverable-without-owning-a-domain/) / [Eclipse LMOS](https://eclipse.dev/lmos/docs/introduction/) / [ANP v1.2](https://github.com/agent-network-protocol/AgentNetworkProtocol) | Reference | Emerging decentralized or federated agent discovery layers (`AGNTCY` OCI + libp2p DHT, `NandaIndex` CRDT gossip, `LMOS` W3C WoT + mDNS/MQTT, `ANP` `did:wba`). | Track maturity and profile ARM memory footprint before considering any of them for home boxes; needs further research. |
| [Solid Protocol](https://solidproject.org/ED/protocol) | Reference | Editor draft 0.12.0 (Oct 2026) for user-controlled pods and scoped access. Cannot stop downstream copying and has no calendar or free/busy support. | Study revocation and minimal disclosure across two implementations. |
| [ActivityPub](https://www.w3.org/TR/activitypub/) | Reference | Federated activity and content updates (see also `FEP-0837` above). | Test whether a shared host serves a listing when the seller's device is offline. Evaluate reputation and payment separately. |

Candidate Phase 4 approach (needs further research): keep EVY-native P2P markets DNS-free using `PKARR` inside `Iroh` for endpoint lookup, `Freenet` WebAssembly contracts for offline-live listings (with monotonic revisions, withdrawal tombstones, `tbDEX`-style salted `privateData` and optional `Valueflows` terms), formally checked with `Quint`, alongside `OpenID4VP/HAIP 1.0` + `Bitstring/Token Status Lists` + `Multipaz` for private eligibility checks and an optional `Nostr Open Markets` bridge.

Note on Beckn and ONDC: the Beckn and ONDC teams did significant pioneering work demonstrating open commerce discovery at population scale in India ([India Economic Survey 2024-25](https://www.indiabudget.gov.in/budget2025-26/economicsurvey/doc/eschapter/echap08.pdf)), and their real-world operational challenges remain useful open questions for EVY: who handles support when an order fails ([distributed transaction network study](https://doi.org/10.1016/j.infsof.2026.108016)), and do sellers stay once subsidies end ([Business Standard, May 2025](https://www.business-standard.com/companies/news/ondc-ecommerce-failure-struggles-india-125050501101_1.html))? However, EVY will not use Beckn or NFH due to Beckn v2's `CC BY-NC-SA 4.0` spec licence conflict with `GPL-3.0-only`, mandatory public webhook (`bapUri`) and Global Root Registry assumptions, and non-standard HTTP signing.

## Home devices

Used in [Phase 5](roadmap.md#phase-5-connected-devices).

Can EVY control a permitted device offline and tell whether a command succeeded?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Home Assistant](https://www.home-assistant.io/) | Start here | Local-first home automation with broad device support (2026.11.3 as of 28 Nov 2026). Runs on the user's existing install, not the EVY box. | Grant access to one light and toggle it with the internet unplugged. |
| [Matter](https://csa-iot.org/all-solutions/matter/) | Complement | Smart-home interoperability standard. Does not cover cars or most appliances; spec terms are CSA-restricted. | Device types, controller support, commissioning, Thread requirements and multi-admin behaviour. |
| [MQTT](https://mqtt.org/) | Complement | Lightweight pub/sub for existing devices. Use a separate schema for device commands and state. | Broker permissions, offline behaviour and stale retained messages. |
| [OpenADR 3.1](https://github.com/grid-coordination/openadr3-specification) | Later | Apache-2.0 OpenAPI grid-flexibility standard with MQTT notifications for home gateways. | Evaluate for home energy scheduling and EV charging alongside local MQTT; needs further research. |
| [S2 Standard](https://s2standard.org/) / [Shapeshifter (UFTP)](https://github.com/shapeshifter/shapeshifter-specification) | Later | Apache-2.0 energy standards (`S2` / `EN 50491-12-2` for in-home energy devices alongside Matter; LF Energy `Shapeshifter` for grid flexibility markets). | Evaluate alongside Matter energy management if Phase 5 expands into solar, batteries or EVs; needs further research. |

## Phones

Used in [Phase 3](roadmap.md#phase-3-connected-services) and [Phase 6](roadmap.md#phase-6-everyday-computing).

Which calls, messages and essential services can EVY complete on a stock phone, and which platform locks stop the rest?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Android default roles](https://developer.android.com/reference/android/app/role/RoleManager) | Start here | With user consent, an app can become the home screen, dialer and SMS app. Android keeps emergency calls in the built-in dialer and blocks call-audio capture. | Calls, messages, screen reader and large text on a stock phone; log every blocked task. |
| [Asterisk](https://github.com/asterisk/asterisk) / [FreeSWITCH](https://github.com/signalwire/freeswitch) | Start here | Open-source PBX servers for the Phase 3 phone-call route (a carrier still supplies the phone number). | Place a booking call to a willing restaurant: announce EVY as an AI upfront, measure speech lag, read back the booking and hand over to the user. |
| [Twilio Voice](https://www.twilio.com/docs/voice) | Compare | Paid voice API and phone numbers. | Streamed-audio latency, number registration rules and cost per completed booking against a self-hosted PBX. |
| [KISS launcher](https://github.com/Neamar/KISS) | Complement | GPL-3.0 search-first Android launcher under 500 KB. | Test as a base for an EVY home screen: search, contacts, screen reader and large text. |
| [whisper.cpp](https://github.com/ggml-org/whisper.cpp) / [Piper](https://github.com/OHF-Voice/piper1-gpl) | Complement | Local speech-to-text (MIT) and text-to-speech (GPL-3.0-or-later; each voice carries its own licence). | Accuracy, latency and RAM on a phone and a 2 GB board. |
| [iOS default apps](https://developer.apple.com/documentation/callkit/preparing-your-app-to-be-the-default-calling-app) | Restricted | iOS 18.2+ allows a default calling or messaging app, never a replacement home screen. | App Intents and Shortcuts as the iPhone route. |
| [Android AppFunctions](https://developer.android.com/ai/appfunctions) | Restricted | Experimental Android 16 API for apps to expose actions to an assistant. Only system assistants can call other apps' functions. | Expose EVY's own functions and log tasks that require a system caller. |
| [Mobilerun](https://github.com/droidrun/mobilerun) | Restricted | MIT agent (formerly Droidrun) that drives Android apps through the accessibility service. | Check compliance with [Google Play's accessibility policy](https://support.google.com/googleplay/android-developer/answer/10964491) and each provider's terms. |

EVY announces itself as AI at the start of every call. Legal rules vary by region (see the [FCC 2024 ruling](https://docs.fcc.gov/public/attachments/FCC-24-17A1.pdf) and [Article 50 of the EU AI Act](https://eur-lex.europa.eu/eli/reg/2024/1689/oj/eng)). Run the restaurant booking call through a phone service and record every point where a human has to take over.

## EVY hardware

Used in [Phase 7](roadmap.md#phase-7-evy-hardware).

Which complete home device can run the Phase 1 assistant for $50? Which phone handles EVY's everyday tasks, including handoffs to Wallet and banking apps?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Raspberry Pi 5](https://www.raspberrypi.com/news/price-increases-for-2gb-raspberry-pi-4-and-raspberry-pi-5/) / [Zero 2 W](https://www.raspberrypi.com/products/raspberry-pi-zero-2-w/) | Start here | Official prices after the Oct 2026 hike: Pi 5 1 GB \$45, 2 GB \$77.50, Zero 2 W (512 MB) \$15. | Idle watts at the wall, 0.5B and 1.5B models on llama.cpp, and the runtime alone on a Zero 2 W. |
| [GrapheneOS on Pixel](https://grapheneos.org/) | Start here | Hardened Android for Pixel phones; Pixel 10a is $499 with seven years of updates, and Motorola support is expected in 2027. | EVY as home screen, dialer and SMS app, plus every essential service. |
| [Orange Pi Zero 3W](https://www.cnx-software.com/2026/04/15/orange-pi-zero-3w-an-allwinner-a733-sbc-in-raspberry-pi-zero-form-factor/) / [RK3588 boards](https://github.com/airockchip/rknn-llm) | Compare | Orange Pi Zero 3W (4 GB) listed at $50 board-only in April 2026 with no mainline Linux support. RK3588 boards run models on an NPU through Rockchip's closed runtime. | Idle watts and Rockchip's runtime against llama.cpp. |
| [Used thin client](https://computingforgeeks.com/best-used-thin-client-homelab/) | Compare | Refurbished Dell Wyse 5070 units sold for \$40 to \$70 in 2026 with PSU and storage, idling around 2.7 W. | Model speed, idle watts and ongoing used supply. |
| [Fairphone with /e/OS](https://www.fairphone.com/) | Compare | Repairable phone shipping with /e/OS for €699 (Nov 2026), software support stated to 2033. | Banking, payments and passes on the device. |
| [Linux phones (Nura)](https://nura.eco/) | Compare | postmarketOS renamed to Nura in September 2026. | Calls, SMS, emergency calls on a local carrier, plus the banking apps and passes from Phase 6. |
| [exo](https://github.com/exo-explore/exo) / [llama.cpp RPC](https://github.com/ggml-org/llama.cpp/tree/master/tools/rpc) / [Petals](https://github.com/bigscience-workshop/petals) | Reference | Distributed inference. None are safe on an untrusted network. exo is CPU-only on Linux, llama.cpp warns its RPC mode is insecure, and Petals has had no release since 2023. | Keep on a trusted LAN if you test them at all. |
| [Play Integrity](https://developer.android.com/google/play/integrity/verdicts) | Restricted | Android device integrity verdicts that banking and payment apps can require. | Run essential apps on each candidate OS and record what works or breaks. |
