**EVY** · [Vision](vision.md) · [Roadmap](roadmap.md) · **Tools and protocols**

# Tools and protocols

Desk research as of 28 November 2026. We have not benchmarked these candidates yet. Before adopting anything on this list, check its security history, hardware compatibility and licence, including whether we can redistribute it with GPL-3.0-only EVY. See the [roadmap glossary](roadmap.md) for EVY terms.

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

## Agent runtimes

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

Which runtime resumes a scheduled task after a restart on low-memory hardware?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Hermes Agent](https://hermes-agent.nousresearch.com/docs) | Compare | Personal assistant with memory, skills and scheduling. | Offline setup, small models, task recovery and permission checks. |
| [Linger](https://heylinger.com/) | Compare | Desktop personal agent that stores memory locally and works with Pi, Claude Code or Codex. | Run a scheduled routine offline with Pi and a local model. Restart Linger and check whether the routine resumes with its saved context. |
| [minimind](https://minimind.org/) | Compare | Hosted agent platform with scheduled workflows that can wait for events. | Schedule a reminder that waits for a reply, disconnect the client, then reconnect and reply. Check whether the workflow resumes exactly once. |
| [OpenClaw](https://docs.openclaw.ai/) | Compare | Full personal-agent runtime built on Pi. | Compare install footprint, channels, scheduling, local models, isolation and extension maintenance against Hermes. |
| [Pi](https://pi.dev/) | Compare | MIT harness with an SDK and RPC interface; [1.7.0](https://github.com/earendil-works/pi/releases) as of 27 Nov 2026. | Embedding, skill reuse, model routing and durable execution. Measure how much scheduling, permissions and personal memory EVY would have to build on top. |
| [OpenBot (getopenbot)](https://docs.getopenbot.com/introduction/) | Compare | Local-first event harness with file storage and plugins. Unrelated to OpenBot (CopilotKit) under Apps and interfaces. | State recovery, plugin boundaries, local inference and remote access. |
| [PicoClaw](https://github.com/sipeed/picoclaw) | Compare | Go assistant for small boards. Pre-1.0, and the maintainer warns against production use. Its tiny RAM figure leaves out model inference. | Idle RAM, CPU, power draw and tool reliability on ARM. |
| [ZeroClaw](https://github.com/zeroclaw-labs/zeroclaw) | Compare | Modular Rust personal agent. | Compare ARM builds, idle resource use, local model support, scheduling and security against PicoClaw. |

## Messaging

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

Which channels let someone start a private task in one place and continue it elsewhere? Telegram and email are a good first pair, with push services for reminders.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Telegram Bot API](https://core.telegram.org/bots/api) | Start here | Bot messaging API. Bot chats are not end-to-end encrypted. | Direct messages, account linking and scoped access. |
| [IMAP](https://www.rfc-editor.org/rfc/rfc9051.html) / [SMTP](https://www.rfc-editor.org/rfc/rfc5321.html) / [JMAP](https://jmap.io/) | Start here | Standard email protocols. | Account linking, threading, attachments, forwarded mail and unknown senders. Check the mail provider's DMARC result for domain authenticity, and verify that each reply matches the linked user and task before acting. |
| [Web Push](https://www.rfc-editor.org/rfc/rfc8030.html) | Start here | Standard browser push with encrypted payloads and keys each EVY generates locally. On iPhone, the user adds the web app to the Home Screen and allows notifications. Apple, Google or Mozilla still route the message. | Subscribing, revoking, key rotation and delivery. |
| [Hermes messaging gateway](https://hermes-agent.nousresearch.com/docs/user-guide/messaging) / [OpenClaw channels](https://docs.openclaw.ai/channels/index.html) | Compare | Built-in channel adapters that follow whichever runtime we pick. | Setup, private identity linking, session continuity, media, access revocation and scheduled notifications. |
| [Slack API](https://docs.slack.dev/) | Compare | Work and group chat API. | Direct messages, account linking, workspace approvals and scoped access. |
| [Matrix](https://spec.matrix.org/latest/) | Compare | Open, self-hostable messaging with federation and bridges to other networks. | Private rooms, encryption and access revocation. |
| [signal-cli](https://github.com/AsamK/signal-cli) | Compare | Unofficial Signal client. | Maintenance risk, account setup, Signal's terms and end-to-end encryption boundaries. |
| [ntfy](https://docs.ntfy.sh/) | Compare | Self-hostable notification server (Apache-2.0 or GPLv2). Its iOS app relies on ntfy.sh to pass a message ID, then fetches the body from the user's server. | Evaluate both as a ready-made tool and as a blueprint for an EVY relay. |
| [Twilio Messaging](https://www.twilio.com/docs/messaging) | Later | Phase 6 paid SMS service. Never send sensitive data or approve sensitive actions by SMS alone. | Delivery, number provisioning, opt-in and carrier costs. |
| [UnifiedPush](https://unifiedpush.org/) | Later | Phase 6 push standard for the Android launcher with self-hostable distributors like ntfy. Works without Google services, not on iOS. | Compare against Google FCM, which requires a Firebase project and service account. |
| [WhatsApp Business Platform](https://developers.facebook.com/documentation/business-messaging/whatsapp/overview) | Restricted | [Meta's terms](https://www.facebook.com/legal/Meta-Terms-for-WhatsApp-Business-Platform) (s. 4.7) ban primary AI assistants outside [listed phone country codes](https://developers.facebook.com/documentation/business-messaging/whatsapp/pricing/ai-providers) (EEA, Brazil and, since 15 Oct 2026, Türkiye). | Do not count on Australian availability or build on unsupported workarounds. |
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
| [Iroh](https://www.iroh.computer/) | Start here | Dials a device by public key, punches through home routers and falls back to a relay. MIT or Apache-2.0; stable 1.0 since June 2026 with Swift bindings. Public relays are rate-limited with no uptime guarantee. | QR pairing, key revocation, direct-connection rate on mobile networks and a self-hosted relay. |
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
| [EVY server-driven UI](../evy/sdui.md) | Compare | EVY's flows, pages and 19 JSON Schema row types, bound to synced records with ordered on-device actions in SwiftUI. Lacks accessibility fields and a model output format so far. | Small-model generation of the same screens as the other formats. |
| [A2UI](https://a2ui.org/) | Compare | Apache-2.0 protocol (1.0 on 11 Nov 2026) with flat components, JSON Pointer bindings, client-registered UI Catalogues and accessibility attributes. React, Lit, Angular, Flutter and SwiftUI renderers are still 0.x; Compose is alpha. | Render EVY rows as an A2UI UI Catalogue in SwiftUI. |
| [OpenUI](https://www.openui.com/) | Compare | MIT line-based UI language (OpenUI Lang 1.0) from Thesys, with a streaming parser and React, Vue, Svelte and Angular renderers. No native iOS or Android renderer. | Token count and validity with a small local model, plus the cost of writing a native renderer. |
| [json-render](https://json-render.dev/) | Compare | Apache-2.0 Vercel Labs format with a root, flat elements, custom UI Catalogue, state bindings, visibility rules and streamed patches. Supports web, React Native and partial SwiftUI. | Same two screens and the effort to map EVY rows. |
| [AG-UI](https://docs.ag-ui.com/introduction) | Complement | MIT 1.0 event protocol over HTTP covering run lifecycle, messages, tool calls, interrupts and state patches. Carries A2UI or MCP Apps payloads; Swift SDK is community-maintained. | Streaming, resuming after an interrupt and reconnecting against EVY's change notifications. Enforce auth separately. |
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

Do not sandbox what does not run code. EVY's own apps are declarative, and EVY checks their actions against a closed set when you save the app. A policy gate is enough. Save OS and WASM sandboxing for skills and apps that ship executable code.

```mermaid
flowchart LR
  Decl["Declarative EVY app"] --> Gate["Policy gate<br/>OPA · Cedar · OpenFGA"]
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
| [Open Policy Agent](https://www.openpolicyagent.org/docs) | Compare | Policy engine kept separate from model output. | Scoped operations, spend limits and deny-by-default; compare against Cedar or a small typed policy gate on constrained hardware. |
| [OpenFGA](https://openfga.dev/) | Compare | Relationship-based authorisation service. | Grant a skill view access to one reservation; check that EVY allows lookup, blocks cancellation and blocks a second reservation, then revoke and time how fast lookup fails. Compare latency and RAM on ARM with Cedar and OPA. |
| [Sandbox Runtime](https://github.com/anthropics/sandbox-runtime) | Compare | Apache 2.0 OS-sandbox wrapper (0.0.x, Nov 2026) using Seatbelt on macOS, bubblewrap on Linux and a restricted account on Windows, plus network filtering. | Blocked reads of unrelated files, network denial and startup cost on ARM Linux. |
| [NVIDIA OpenShell](https://docs.nvidia.com/openshell/latest/how-it-works/policies/overview) | Compare | Agent sandbox with filesystem and outbound network policies. | Confirm a skill can read its input, cannot read unrelated files, and loses endpoint access when you revoke network permission mid-task. |
| [nono](https://nono.sh/) | Compare | Sandboxes executable skills with Landlock (Linux) and Seatbelt (macOS), with a proxy that injects credentials on approved requests. | On the ARM Linux board, give a booking skill read-only access to a mock provider; check lookup works, cancellation fails and the skill never sees the test token. |
| [Landlock](https://docs.kernel.org/userspace-api/landlock.html) | Compare | Linux kernel self-sandboxing without extra privileges (files since 5.13, network ports since 6.7). | Check which kernel version the ARM board runs and test a safe fallback when features are absent. |
| [Cedar](https://github.com/cedar-policy/cedar) | Compare | Apache 2.0 policy language and Rust engine (with JS, TS, Java and Go bindings) that validates policies against a schema. | Compare per-action latency, footprint and auditability against OPA. |
| [bubblewrap](https://github.com/containers/bubblewrap) | Complement | Linux sandbox under Flatpak and Sandbox Runtime. Sets no policy itself and requires unprivileged user namespaces. | Check kernel and namespace support on the target ARM board. |
| [Temporal](https://docs.temporal.io/workflows) | Compare | Heavyweight durable workflow engine with timers and recovery. Deterministic orchestration still requires idempotent side effects. | Reach for this only if SQLite cannot recover or coordinate jobs; avoid requiring a separate server on a small device. |
| [BetterClaw (workflow enforcement)](https://github.com/jfan22/BetterClaw) | Reference | Early Apache 2.0 layer that compiles instructions into workflow graphs and gates tool calls. Documented for OpenClaw and Cowork; Hermes on the roadmap. | Trigger a tool call outside the approved graph and check whether BetterClaw blocks and logs it. |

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

Can EVY publish an app definition to the app catalogue by default, honour a request to keep one private and keep credentials and personal data out of every release? Verify downloads and revocation from a second user's device.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Agent Skills](https://agentskills.io/specification) | Start here | Open SKILL.md format (Apache 2.0, moving to the Linux Foundation) that Hermes Agent, OpenClaw and Pi all read. Defines name and description only, not versions, hashes or signatures. | Validate skills and store version metadata in the skill catalogue. |
| [minisign](https://jedisct1.github.io/minisign/) | Start here | Server-free, account-free file signing (ISC licence). | Pin a contributor key, recover from a lost key, and reject an older release even when validly signed. |
| [Gitleaks](https://github.com/gitleaks/gitleaks) | Start here | MIT secret scanner for files and git history. The author now ships security patches only. | Scan a skill or app before publishing, count false positives on examples and confirm it blocks a planted key. |
| [OpenSpec](https://openspec.dev/) | Complement | Markdown workflow for contributors and coding agents to propose behaviour changes, review scenarios and verify implementations before archiving. | Try it on private app publishing. Write the expected outcome on a second user's device, turn it into an end-to-end test and see if review catches an accidental public listing. |
| [The Update Framework](https://theupdateframework.io/) | Compare | Signed catalogue metadata with rollback protection, key rotation and revocation (maintained in Python and Go). Requires one online key. | Sign both catalogues and test revoking a bad release. |
| [Sigstore](https://www.sigstore.dev/) / [Cosign](https://docs.sigstore.dev/cosign/verifying/verify/) | Compare | Release signing via OpenID Connect and Sigstore's public services, or with a self-managed key. | For keyless signing, confirm a second device accepts the expected signer and issuer, rejects a tampered archive and rejects a valid signature from another publisher. Keep code review and secret scanning. |
| [Betterleaks](https://github.com/betterleaks/betterleaks) | Compare | MIT secret scanner from the Gitleaks maintainers, at release candidate. | Run alongside Gitleaks on the same sample files; count missed secrets and false alarms. Disable live secret checks during automated review. |
| [MCP Registry](https://modelcontextprotocol.io/registry/about) | Reference | Official MCP server registry (preview as of Nov 2026) with name-ownership checks. | Study its record fields and name verification for our catalogues; do not depend on it. |

Scanners are not enough. [Unit 42 (June 2026)](https://unit42.paloaltonetworks.com/openclaw-ai-supply-chain-risk/) found five malicious skills in OpenClaw's public registry that passed its scanners. Test how EVY contains skills that pass a scanner, not only ones that trip it.

## Service connectors and commerce

Used in [Phase 3](roadmap.md#phase-3-connected-services) and [Phase 4](roadmap.md#phase-4-people-and-markets).

Can one app complete the same task with two independent providers? A marketplace is a likely first service. For rides, compare quotes, book with the chosen company and handle cancellation.

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [OpenAPI](https://spec.openapis.org/oas/latest.html) | Start here | HTTP API spec; v3.2.1 (10 Sep 2026). | Import documented APIs while keeping 3.0/3.1 support; validate inputs and outputs, version operations and preserve provider-specific features. |
| [MCP](https://modelcontextprotocol.io/specification/2026-07-28) | Start here | Tool discovery and invocation spec (2026-07-28 revision). Use a separate schema for commerce. | Put a thin MCP facade over the EVY gateway; test backwards compatibility, authorisation and untrusted tool output. |
| [Arazzo](https://spec.openapis.org/arazzo/latest.html) | Start here | OpenAPI Initiative workflow format (v1.1.0, 17 May 2026) for ordered API steps, inputs, success checks and outputs. | Save a quote-and-book connector as a workflow, replay it without a model and detect upstream API breakage. |
| [WebMCP](https://github.com/webmachinelearning/webmcp) | Compare | Structured in-page tools; Chrome and Edge are running origin trials ([implementation status](https://github.com/webmachinelearning/webmcp/blob/main/implementation-status.md)). Does not replace a backend connector. | Test supported browsers and participating sites. |
| [UCP](https://ucp.dev/) | Compare | Evolving retail checkout spec covering merchant discovery, cart, checkout and orders. Do not assume hotel, food or mobility support. | Check current version, supported verticals and live merchants. |
| [ACP](https://www.agenticcommerce.dev/) | Compare | Apache 2.0 retail checkout spec. UCP and ACP cover retail; for bookings, evaluate [Beckn 2.0](#beckn-2-0). See [commerce protocol comparison](https://cartforagents.com/guides/agentic-commerce-protocols). | Merchant-of-record flow, order status and delegated payment with a willing merchant. |
| [Poppy (Personal Agent Protocol)](https://personalagentprotocol.org/docs/1.0/spec) | Compare | Single-vendor protocol; Sierra [released 1.0](https://sierra.ai/blog/releasing-poppy) on 13 Nov 2026 and reports a Shopify merchant rollout. | Find participating businesses and permitted routes; test real access, consent and scope. |
| [Arazzo Runner](https://github.com/jentic/arazzo-engine) | Compare | Apache-2.0 Python Arazzo runner. Pre-1.0 with no commits since June 2026. | Compare against Respect on model-free replay, credential injection and maintenance. |
| [OAuth 2.0](https://www.rfc-editor.org/info/rfc6749/) | Complement | Delegated authorisation instead of shared passwords. Follow [RFC 9700](https://www.rfc-editor.org/info/rfc9700/) and native-app guidance. | Scopes, PKCE, token storage and revocation. |
| [AP2](https://ap2-protocol.org/) | Complement | Candidate protocol for recording payment consent alongside EVY's transaction log. A separate payment provider moves the money. | Consent expiry and provider support. |
| [Redocly Respect](https://redocly.com/docs/cli/commands/respect) | Complement | MIT CLI that executes Arazzo workflows against live endpoints and checks success criteria. | Run 1.1 files against a provider sandbox and measure RAM on a low-memory ARM board. |
| [OpenRPC](https://spec.open-rpc.org/) | Complement | Interface spec for JSON-RPC 2.0 (v1.4.1, Feb 2026), which EVY's gateway uses. Arazzo cannot reference it. | Generate a spec from the gateway's methods and validate requests and replies against it. |
| [Open Data Contract Standard (ODCS)](https://bitol.io/odcs/) | Complement | Bitol v3.2.0 YAML contract defining field meanings, feed ownership, quality rules and refresh schedules. | Test whether it adds useful guarantees to a marketplace feed using EVY's item schema for field definitions. |
| [Playwright](https://playwright.dev/) | Fallback | Phase 3 browser automation fallback when no structured API exists. | Use only where the provider permits automation. |
| [Appium](https://appium.io/) | Fallback | Phase 3 mobile UI fallback when no other permitted route works. | Run on a supported device with the provider's permission. |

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
| [PayTo](https://www.auspayplus.com.au/solutions/payto) | Compare | Australian bank-app payment approval using PayID to identify an account. | Payments, refunds and dispute handling through a participating provider. |
| [Open Payments](https://openpayments.dev/) | Compare | Open API standard (Apache-2.0, v1.5.1, Nov 2026) where each party keeps its own account provider and grants carry amount and time caps. | Find participating account providers; test grant caps and revocation between them. |
| [Stripe shared payment tokens](https://docs.stripe.com/agentic-commerce/concepts/shared-payment-tokens) | Restricted | Scoped, revocable assistant payment token used by ACP. Preview only, unavailable in Australia, and requires Stripe on both sides. | Track general availability; unusable for Australian tests today. |

Compare how AP2 records payment approval against how the chosen provider authorises, captures and refunds a charge. Confirm both sides can use their own providers and see every fee before confirming.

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
| <a id="beckn-2-0"></a>[Beckn 2.0](https://github.com/beckn/protocol-specifications-v2) | Start here | Open commerce network spec (2.0 LTS; v1 is end of support). Spec text is CC BY-NC-SA 4.0, so confirm commercial terms. | Catalogue discovery, signed requests, callbacks, fulfilment, support and matching domain profiles between independent nodes. |
| [Freenet](https://freenet.org/) | Start here | P2P network hosting shared state without a central server, governed by "contracts" (code controlling each piece of shared state) for catalogues like items, drivers and restaurants. | Availability while the publisher is offline, write rules, abuse handling, publisher key recovery and node footprint on small hardware. Compare discovery against Beckn. |
| [OpenID4VP](https://openid.net/specs/openid-4-verifiable-presentations-1_0.html) / [OpenID4VCI](https://openid.net/specs/openid-4-verifiable-credential-issuance-1_0.html) | Start here | Final 2025 standards for presenting and issuing verifiable credentials. | Present a single claim ("licence valid"), prove holder ownership and choose trusted issuers. |
| [Passkeys (WebAuthn)](https://www.w3.org/TR/webauthn-3/) | Start here | W3C Recommendation (August 2026). Private keys stay on the device or sync via the platform; EVY holds only public keys. | Pair a replacement phone after a loss, sign in on a second device and unlock a local encrypted backup. |
| ISO mobile driving licence | Compare | ISO/IEC 18013-5 mobile driving licence standard. [Multipaz](https://github.com/openwallet-foundation/multipaz) (Apache-2.0) implements it alongside SD-JWT VC and OpenID4VP. Australian issuer support is unverified. | In-person and online verification checks. |
| [SLIP-39](https://github.com/satoshilabs/slips/blob/master/slip-0039.md) | Compare | Splits a secret into word-list shares held by trusted guardians. | Split a device backup key across guardians, recover with threshold shares and no server, lose a share and test collusion. |
| [W3C Verifiable Credentials](https://www.w3.org/TR/vc-data-model-2.0/) | Complement | 2.0 W3C Recommendation (May 2025); see the [overview](https://www.w3.org/TR/vc-overview/) for the data model. | Check which claims trusted issuers sign and which a holder can disclose individually; compare against SD-JWT VC and mobile driving licences over OpenID4VP. |
| [A2A](https://a2a-protocol.org/) | Complement | Agent-to-agent discovery and delegated tasks ([v1.0.1](https://github.com/a2aproject/A2A/releases), May 2026) for one person's EVY negotiating with another's. Keep deterministic APIs for predictable transactions. | Interoperability, async updates and cancellation across independent agents. |
| [SD-JWT VC](https://datatracker.ietf.org/doc/draft-ietf-oauth-sd-jwt-vc/) | Complement | Selective-disclosure credential format; check the [draft status](https://datatracker.ietf.org/doc/draft-ietf-oauth-sd-jwt-vc/) before pinning a version. | Disclose only "licence valid", check revocation status and verify issuer keys. |
| [FIDO Credential Exchange](https://fidoalliance.org/specs/cx/cxf-v1.0-ps-20250814.html) | Complement | 2025 standard for moving passkeys between managers; supported on iOS 26+. | Export and import a passkey between two credential managers. |
| [Solid Protocol](https://solidproject.org/ED/protocol) | Reference | Editor draft 0.12.0 (Oct 2026) for user-controlled pods and scoped access. Cannot stop downstream copying and has no calendar or free/busy support. | Study revocation and minimal disclosure across two implementations. |
| [ActivityPub](https://www.w3.org/TR/activitypub/) | Reference | Federated activity and content updates. | Test whether a shared host serves a listing when the seller's device is offline. Evaluate reputation and payment separately. |

India's ONDC runs on Beckn ([India Economic Survey 2024-25](https://www.indiabudget.gov.in/budget2025-26/economicsurvey/doc/eschapter/echap08.pdf)), and its real-world headaches are our open questions: who handles support when an order fails ([distributed transaction network study](https://doi.org/10.1016/j.infsof.2026.108016)), and do sellers stay once subsidies end ([Business Standard, May 2025](https://www.business-standard.com/companies/news/ondc-ecommerce-failure-struggles-india-125050501101_1.html))?

## Home devices

Used in [Phase 5](roadmap.md#phase-5-connected-devices).

Can EVY control a permitted device offline and tell whether a command succeeded?

| Tool or protocol | Status | What it is | What to test |
| --- | --- | --- | --- |
| [Home Assistant](https://www.home-assistant.io/) | Start here | Local-first home automation with broad device support (2026.11.3 as of 28 Nov 2026). Runs on the user's existing install, not the EVY box. | Grant access to one light and toggle it with the internet unplugged. |
| [Matter](https://csa-iot.org/all-solutions/matter/) | Complement | Smart-home interoperability standard. Does not cover cars or most appliances. | Device types, controller support, commissioning, Thread requirements and multi-admin behaviour. |
| [MQTT](https://mqtt.org/) | Complement | Lightweight pub/sub for existing devices. Use a separate schema for device commands and state. | Broker permissions, offline behaviour and stale retained messages. |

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
