**EVY** · [Vision](vision.md) · [Roadmap](roadmap.md) · **Tools and protocols**

# Tools and protocols

Desk research, 28 November 2026. EVY has yet to benchmark these candidates. Before adopting a release, check its security record, compatibility and licence for the intended use, including redistribution with GPL-3.0-only EVY. See the [roadmap glossary](roadmap.md#terms).

<details>
<summary>Tool groups and evaluation labels</summary>

- **Start here**: the first experiment for this job.
- **Compare**: an alternative to test against "Start here", or against the other "Compare" rows where no starting point is chosen.
- **Complement**: works alongside another row; not an alternative to it.
- **Fallback**: try this if the preferred integration cannot complete the task.
- **Later**: defer the experiment until the phase or prerequisite named in the entry.
- **Reference**: read for ideas or data; nothing to adopt.
- **Restricted**: terms or access limit its use.

[Agent runtimes](#agent-runtimes) · [Messaging](#messaging) · [Models and costs](#models-and-costs) · [Pairing and remote access](#pairing-and-remote-access) · [Apps and interfaces](#apps-and-interfaces) · [Workflows and permissions](#workflows-and-permissions) · [Searching the index](#searching-the-index) · [Publishing skills and apps](#publishing-skills-and-apps) · [Service connectors and commerce](#service-connectors-and-commerce) · [Payments](#payments) · [Calendars](#calendars) · [Identity and listings](#identity-and-listings) · [Home devices](#home-devices) · [Phones](#phones) · [EVY hardware](#evy-hardware)

</details>

## Agent runtimes

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

Which runtime resumes a scheduled task after a restart on low-memory hardware?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Hermes Agent](https://hermes-agent.nousresearch.com/docs) | Compare | Personal assistant with memory, skills and scheduling. Test offline setup, small models, task recovery and permission enforcement. |
| [OpenClaw](https://docs.openclaw.ai/) | Compare | Full personal-agent runtime built on Pi. Compare install footprint, channels, scheduling, local models, isolation and extension maintenance with Hermes. |
| [Pi](https://pi.dev/) | Compare | MIT-licensed harness with an SDK and RPC interface. Release [1.7.0](https://github.com/earendil-works/pi/releases) as of 27 Nov 2026. Test embedding, skill reuse, model routing and durable execution. Measure how much scheduling, permissions and personal memory EVY must add. |
| [OpenBot (getopenbot)](https://docs.getopenbot.com/introduction/) | Compare | Local-first event-based harness with file storage and plugins. Test state recovery, plugin boundaries, local inference and remote access. Distinct from OpenBot (CopilotKit) under Apps and interfaces. |
| [PicoClaw](https://github.com/sipeed/picoclaw) | Compare | Go-based assistant for small boards. Measure idle RAM, CPU, power and tool reliability on ARM. Maintainer warns against production deployment before 1.0; small harness RAM does not include model inference. |
| [ZeroClaw](https://github.com/zeroclaw-labs/zeroclaw) | Compare | Rust-based modular personal agent. Compare ARM builds, idle resource use, local model support, scheduling and security against PicoClaw. |

[Thoughtworks Technology Radar, volume 35 (November 2026)](https://www.thoughtworks.com/content/dam/thoughtworks/documents/radar/2026/11/tr_technology_radar_vol_35_en.pdf) puts Pi in Trial. For every runtime, also test stack fit: how it works with EVY's TypeScript and Bun services and its Swift app.

## Messaging

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

Which channels let someone start a private task in one place and continue it elsewhere? Telegram and email are one pair to try. Push services can deliver reminders.

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Telegram Bot API](https://core.telegram.org/bots/api) | Start here | Test direct messages, account linking and scoped access. Do not assume bot messages are end-to-end encrypted. |
| [IMAP](https://www.rfc-editor.org/rfc/rfc9051.html) / [SMTP](https://www.rfc-editor.org/rfc/rfc5321.html) / [JMAP](https://jmap.io/) | Start here | Test account linking, threading and attachments. Check the mail provider's DMARC result as a domain check. Separately verify that a reply belongs to the linked user and task before acting on it. Try forwarded mail and an unknown sender. |
| [Web Push](https://www.rfc-editor.org/rfc/rfc8030.html) | Start here | Standard browser push with encrypted payloads and keys each EVY generates itself. On an iPhone, the user adds the web app to the Home Screen and allows notifications. Apple, Google or Mozilla still deliver the message. Test subscribing, revoking, key rotation and delivery. |
| [Hermes messaging gateway](https://hermes-agent.nousresearch.com/docs/user-guide/messaging) / [OpenClaw channels](https://docs.openclaw.ai/channels/index.html) | Compare | Reuse existing adapters; the choice follows the runtime choice. Compare setup, private identity linking, session continuity, media, access revocation and scheduled notifications. |
| [Slack API](https://docs.slack.dev/) | Compare | For work and group chats. Test direct messages, account linking, workspace approvals and scoped access. |
| [Matrix](https://spec.matrix.org/latest/) | Compare | Open, self-hostable messaging with federation and bridges to other networks. Test private rooms, encryption and access revocation. |
| [signal-cli](https://github.com/AsamK/signal-cli) | Compare | Unofficial Signal client. Evaluate maintenance, account setup, terms and end-to-end encryption boundaries. |
| [ntfy](https://docs.ntfy.sh/) | Compare | Self-hostable notification server, Apache-2.0 or GPLv2. Its iOS app depends on ntfy.sh, which receives only a message ID; the app then fetches the content from the user's server. Test it as a ready-made option and as a model for an EVY relay. |
| [Twilio Messaging](https://www.twilio.com/docs/messaging) | Later | Phase 6. Paid SMS service. Evaluate delivery, number provisioning, opt-in and carrier costs. Avoid sending sensitive content or approving sensitive actions by SMS alone. |
| [UnifiedPush](https://unifiedpush.org/) | Later | Phase 6, for the Android launcher. Open push standard with self-hostable distributors such as ntfy; works without Google services, and not on iOS. Compare Google's FCM, which needs a Firebase project and service account. |
| [WhatsApp Business Platform](https://developers.facebook.com/documentation/business-messaging/whatsapp/overview) | Restricted | [Meta Terms for WhatsApp Business Platform](https://www.facebook.com/legal/Meta-Terms-for-WhatsApp-Business-Platform) (s. 4.7) bar AI providers whose assistant is the primary functionality. Exceptions are [listed by phone country code](https://developers.facebook.com/documentation/business-messaging/whatsapp/pricing/ai-providers): EEA countries, Brazil and, since 15 Oct 2026, Türkiye. Do not assume availability in Australia or use unsupported workarounds. |
| [APNs](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns) | Restricted | Apple's only route to notify a native iOS app. Sending needs a signing key from the developer account that publishes the app, so a self-hosted EVY needs the publisher's relay. Test relaying only an ID, with the app fetching and decrypting the content from EVY. |

Messaging services may retain data, require accounts or charge fees.

## Models and costs

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

Which requests can run locally, and what do they cost?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [llama.cpp](https://github.com/ggml-org/llama.cpp) | Start here | Portable local inference baseline. Test quantized weights, RAM, context length and tool-call correctness on modest ARM and desktop hardware. |
| [SetFit](https://huggingface.co/docs/setfit/index) | Start here | Few-shot classifier with multilabel and ONNX options. Use it for one question: is this a known routine or not. Its labels are fixed at training, so finding new index entries needs search. Measure unseen and mixed requests, confidence and abstention. Evaluate intent and slot extraction separately. |
| [Gemma 4 E2B](https://huggingface.co/google/gemma-4-E2B-it) / [E4B](https://huggingface.co/google/gemma-4-E4B-it) | Start here | Google's on-device models (April 2026, Apache 2.0) with built-in function calling; Google lists about 2.9 GB and 4.5 GB when quantized. Test tool-call accuracy on EVY tasks, peak RAM and tokens per second on a laptop and a low-memory ARM board. |
| [Ollama](https://github.com/ollama/ollama) | Compare | Model packaging and local serving. Compare startup, offline installation, resource overhead and supported model licences. |
| [Qwen3.5 2B / 4B](https://huggingface.co/Qwen/Qwen3.5-4B) | Compare | Apache 2.0 models (February 2026) with documented tool calling. Test the same EVY tool calls, context memory and thinking-mode latency against Gemma 4. |
| [Granite 4.2 3B](https://huggingface.co/ibm-granite/granite-4.2-3b) | Compare | IBM's Apache 2.0 model (August 2026), trained for tool calling, with thinking and non-thinking modes. Test whether non-thinking mode keeps tool accuracy at a usable speed on ARM. |
| [LiteLLM](https://github.com/berriai/litellm) | Complement | Optional gateway and spend tracking for requests sent to a model provider, alongside local inference. Test bring-your-own credentials, data minimization and hard budget limits; review dependencies. |
| [LiteRT-LM](https://github.com/google-ai-edge/LiteRT-LM) | Later | Phase 6. Edge inference runtime. Compare supported hardware and actual memory and power with llama.cpp; do not assume accelerator availability. |
| [RouteLLM](https://arxiv.org/abs/2406.18665) | Reference | The 2024 paper studies routing between stronger and weaker models. Use it to compare escalation cost and quality on EVY tasks. |
| [BFCL v4](https://gorilla.cs.berkeley.edu/leaderboard.html) | Reference | Independent academic function-calling evaluation, last updated 12 April 2026. It lists none of the small models above, whose published scores are vendor-run. Use it to design EVY tests, not to rank models. Check weight redistribution and commercial-use terms for each model. |
| [LFM3-1.7B](https://huggingface.co/LiquidAI/LFM3-1.7B) | Restricted | Liquid AI's 1.7B model (October 2026) for local tool calling, about 1 GB when quantized. Its licence removes commercial rights from organisations with $10M or more in annual revenue. Test tool accuracy; let users download it themselves, do not bundle it. |
| [FunctionGemma 270M](https://huggingface.co/google/functiongemma-270m-it) | Restricted | Very small function-calling model meant to be fine-tuned, gated behind Google's Gemma terms. Test a fine-tuned version against SetFit for routing; check whether the terms allow redistribution. |

[Xybrid device benchmarks](https://www.xybrid.ai/leaderboard?platform=mobile) (Nov 2026) are vendor-run. They show that speed varies by device and model, with incomplete coverage. Use them to design a test, not to predict a $50 EVY device.

## Pairing and remote access

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence).

How does a paired phone reach EVY from outside the home network?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Iroh](https://www.iroh.computer/) | Start here | Library that dials a device by its public key, punches through home routers and falls back to a relay. MIT or Apache-2.0; stable 1.0 since June 2026, with Swift bindings. Public relays are rate-limited and carry no uptime guarantee. Test QR pairing, key revocation, how often a direct connection succeeds on mobile networks, and a self-hosted relay. |
| [WireGuard](https://www.wireguard.com/) | Compare | Encrypted tunnel only: no NAT traversal or key distribution, so a home device needs port forwarding or a coordinator, and iOS needs a VPN configuration the user allows. Test under Headscale against Iroh, including with a work VPN already active. |
| [Headscale](https://headscale.net/stable/) | Complement | Self-hosted coordination layer on top of WireGuard, not an alternative to it. It coordinates the open-source Tailscale clients; Tailscale's own coordination server is proprietary. The phone runs the Tailscale app as a VPN. Test NAT traversal, relays and consumer onboarding. |
| [mDNS](https://www.rfc-editor.org/rfc/rfc6762.html) / [DNS-SD](https://www.rfc-editor.org/rfc/rfc6763.html) | Complement | Local discovery standards that let a phone find EVY on the same Wi-Fi without typing an address. iOS apps must ask for local network access; browsers cannot use mDNS. Test first-run pairing, a denied permission and guest networks. |
| [WebRTC data channels](https://www.rfc-editor.org/rfc/rfc8831.html) | Later | Phase 6, for the web client. Browser peer-to-peer channels that use STUN to find a path and a TURN relay when none exists. Needs a signalling server and a public relay. Test reaching the home EVY from a browser and how often the relay carries traffic. |

Running Iroh without its maker's infrastructure needs a relay on a public server. Measure how often a direct connection succeeds before deciding whether EVY needs one.

## Apps and interfaces

Used in [Phase 2](roadmap.md#phase-2-reusable-skills-and-apps) and [Phase 6](roadmap.md#phase-6-everyday-computing).

Which option produces a usable grocery basket or surf plan with a small local model?

Compare EVY's native rows with A2UI, OpenUI and json-render for describing a screen. Test event transport and service-supplied views separately. For example, EVY could render its own rows as A2UI components, stream changes through AG-UI or embed a service view with MCP Apps.

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [EVY server-driven UI](../evy/sdui.md) | Compare | EVY's flows, pages and rows: 19 JSON Schema row types, bindings to synced records and ordered actions that run on the device, rendered natively in SwiftUI. No accessibility fields or model output format yet. Test small-model generation of the same screens as the other formats. |
| [A2UI](https://a2ui.org/) | Compare | Apache-2.0 protocol, 1.0 on 11 Nov 2026: flat components, JSON Pointer bindings, client-registered component sets and accessibility attributes. Renderers for React, Lit, Angular, Flutter and SwiftUI are still 0.x; Compose is alpha. Test EVY rows as an A2UI component set rendered in SwiftUI. |
| [OpenUI](https://www.openui.com/) | Compare | MIT line-based UI language (OpenUI Lang 1.0) from Thesys, with a streaming parser and React, Vue, Svelte and Angular renderers. No native iOS or Android renderer. Test tokens and validity with a small local model, and the cost of a native renderer. |
| [json-render](https://json-render.dev/) | Compare | Apache-2.0 Vercel Labs format: a root and flat elements, a component set you define, state bindings, visibility conditions and streamed patches. Web, React Native and a partial SwiftUI package. Test the same screens and the cost of mapping EVY rows. |
| [AG-UI](https://docs.ag-ui.com/introduction) | Complement | MIT event protocol, 1.0: run lifecycle, messages, tool calls, interrupts and state patches over HTTP. Carries A2UI or MCP Apps payloads; its Swift SDK is community-maintained. Test streaming, resuming after an interrupt and reconnecting, against EVY's existing change notifications. Enforce auth separately. |
| [UI SDK](https://ui-sdk.dev/) | Complement | Beta Apache-2.0 library of interaction behaviours (focus, selection, popups, drag-and-drop) for web frameworks. Not a UI format or third-party site integration, and no native support. Test accessible web controls a model can operate without screenshots. |
| [MCP Apps](https://modelcontextprotocol.io/extensions/apps/overview) | Complement | MCP extension, stable since January 2026: a service supplies HTML views that the host runs in a sandboxed frame. Web only; A2UI can run inside. Test one service screen in an iOS web view against the same screen as an EVY flow, enforcing sandbox and tool permissions. |
| [OpenBot (CopilotKit)](https://github.com/CopilotKit/OpenBot) | Reference | MIT-licensed app template with AG-UI agents and Mac/Windows desktop apps; mobile clients are early access. Requires CopilotKit Intelligence, which is proprietary: it needs a CopilotKit account and a local licence renewed online every 30 days. Not account-free or fully offline. Study its client, approvals and agent switching. Distinct from OpenBot (getopenbot) under Agent runtimes. |
| [BetterClaw (iOS companion)](https://github.com/BetterClaw-app/betterclaw/) | Reference | OpenClaw companion plugin under AGPL-3.0. Study secure pairing, remote actions and context sync; check app licensing separately. |
| [BetterClaw (hosted platform)](https://www.betterclaw.io/) | Reference | Commercial hosted agent service. Study onboarding, scheduling and approvals. Hosting requires an ongoing subscription. |
| [Shopify Reflex](https://shopify.engineering/reflex) | Reference | Native architecture separating logic from rendering and making screen state testable. Read as engineering guidance, not a drop-in general UI SDK. |

<details>
<summary>How the options compare</summary>

| Format | Native rendering | Work to test on both example screens |
| --- | --- | --- |
| EVY rows | SwiftUI renderer with bindings and ordered actions. | Small-model generation, accessibility fields, Android rendering and streaming updates. |
| A2UI | Map EVY rows to an A2UI component set in SwiftUI. | Bindings, accessibility, ordered actions, navigation and saving a screen for offline use. |
| OpenUI | Prototype the missing native renderers. | Compare generation accuracy, accessibility and offline replay with the same controls. |
| json-render | Partial SwiftUI support. Assess Android rendering separately. | Validation, navigation, accessibility and replay of saved state. |

For each format, render the grocery basket and surf dashboard, run their actions and reopen them offline. Measure the additional work to stream events or host a service view separately.

</details>

[A2UI 1.0 release announcement](https://developers.googleblog.com/en/a2ui-10-build-delightful-fast-reliable-agentic-experiences/) (11 Nov 2026). [OpenUI format benchmark](https://www.openui.com/benchmarks/framework) reports fewer failures for OpenUI than A2UI or json-render in its test. This is a vendor-run benchmark using its own component set and hosted models; rerun on the current releases and small local models before choosing.

## Workflows and permissions

Used in [Phase 1](roadmap.md#phase-1-personal-intelligence) and [Phase 2](roadmap.md#phase-2-reusable-skills-and-apps).

Can a booking resume after a crash, charge once and stay within its permissions?

EVY's own apps are declarative: their actions come from a closed set that is checked when the app is saved. They need permission checks, not a process sandbox. Sandbox only when a skill or app ships code to run.

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [SQLite](https://sqlite.org/) | Start here | Use a persistent local job and state store for simple routines. Test recovery and migrations. |
| [DBOS](https://docs.dbos.dev/) | Compare | Library-based durable execution. Test database requirements, crash recovery and dependency footprint against a plain SQLite job store. |
| [Wasmtime / WASI](https://docs.wasmtime.dev/security.html) | Compare | Run portable modules with only the host access each module needs. Compare resource limits and network denial with containers and operating-system sandboxes. |
| [NanoClaw](https://github.com/nanocoai/nanoclaw/) | Compare | Container-isolated agents and credential gateway; the container side of the isolation comparison. Needs Docker and defaults to Claude through Anthropic's agent SDK; local models go through an add-on. Test filesystem and network limits, Docker overhead and a local model. |
| [IronClaw](https://github.com/nearai/ironclaw) | Compare | Rust runtime with WASM tool isolation and credential injection; WASM isolation inside a full runtime, alongside Wasmtime. Test dynamic tools, endpoint allowlists, recovery and database overhead. Verify defences against malicious tools and prompt injection. |
| [Open Policy Agent](https://www.openpolicyagent.org/docs) | Compare | Policy checks separate from model predictions. Test scoped operations, spending limits and deny-by-default; compare Cedar or a small typed policy gate for constrained hardware. |
| [Sandbox Runtime](https://github.com/anthropics/sandbox-runtime) | Compare | Apache 2.0 wrapper (0.0.x, November 2026) that runs a process under the operating system's own sandbox: Seatbelt on macOS, bubblewrap on Linux, a restricted account on Windows, with network filtering. Test reads of unrelated files, network denial and startup cost on ARM Linux. |
| [Landlock](https://docs.kernel.org/userspace-api/landlock.html) | Compare | Linux kernel feature that lets a process restrict its own file access (from Linux 5.13) and network ports (from 6.7) without extra privileges. Test which version the ARM board's kernel supports and a safe fallback when features are missing. |
| [Cedar](https://github.com/cedar-policy/cedar) | Compare | Apache 2.0 policy language and Rust engine with JavaScript, TypeScript, Java and Go support; policies are checked against a schema. Compare per-action checks, footprint and review effort with Open Policy Agent. |
| [bubblewrap](https://github.com/containers/bubblewrap) | Complement | Linux sandbox that Flatpak and Sandbox Runtime build on. It sets no policy itself and needs unprivileged user namespaces. Test on the kernel and namespace settings of the target ARM system. |
| [Temporal](https://docs.temporal.io/workflows) | Compare | Only if the local job store cannot recover or coordinate jobs. Durable workflows, timers and recovery. Deterministic orchestration still needs idempotent side effects. Test service footprint; avoid requiring a separate server on every small device. |
| [BetterClaw (workflow enforcement)](https://github.com/jfan22/BetterClaw) | Reference | Early Apache 2.0 layer that compiles instructions into workflow graphs and gates tool calls. Study approvals, audit, deviation handling and bypass resistance. OpenClaw and Cowork integrations have documentation; Hermes support is on the project's roadmap. |

## Searching the index

Used in [Phase 2](roadmap.md#phase-2-reusable-skills-and-apps).

Can EVY find the right skill or app among 100,000 index entries on a small device, and add an entry without retraining anything?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [SQLite FTS5](https://sqlite.org/fts5.html) | Start here | Full-text search built into SQLite, with relevance ranking. Test 100,000 synthetic entries: recall on example intents, adding an entry, index size, query latency and RAM on a low-memory ARM board. |
| [sqlite-vec](https://github.com/asg017/sqlite-vec) | Compare | Vector search extension for SQLite, MIT or Apache 2.0. Pre-1.0, with no commits since May 2026, so maintenance is a risk. Test 100,000 vectors alone and combined with FTS5, and ARM builds. |
| [all-MiniLM-L6-v2](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2) | Compare | Much smaller Apache 2.0 embedding model (23M parameters, 2022) that only reads short inputs. Use it as the size floor: compare recall, storage and embedding time with EmbeddingGemma 2. |
| [EmbeddingGemma 2](https://huggingface.co/google/embeddinggemma-2) | Complement | Apache 2.0 embedding model (September 2026) that turns text into vectors for sqlite-vec; its text model has 270M parameters. Test embedding time per entry on ARM and recall against FTS5 alone. |
| [Hybrid search with SQLite](https://alexgarcia.xyz/blog/2024/sqlite-vec-hybrid-search/) | Reference | Worked example (October 2024) of combining FTS5 and sqlite-vec results. Use it to design text-only, vector-only and combined runs on the same test. |

## Publishing skills and apps

Used in [Phase 2](roadmap.md#phase-2-reusable-skills-and-apps).

Can EVY publish an app definition by default, honour a request to keep one private and keep credentials and personal data out of every release? Test verification and revocation from a second user's device.

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Agent Skills](https://agentskills.io/specification) | Start here | Open format for a skill as a SKILL.md file (Apache 2.0, moving to the Linux Foundation), read by Hermes Agent, OpenClaw and Pi. It defines a name and description, not versions, hashes or signatures. Test validating skills and keeping version data in the index. |
| [minisign](https://jedisct1.github.io/minisign/) | Start here | File signing with no server or account (ISC licence). Test pinning a contributor's key, losing a key, and rejecting an older release that is still validly signed. |
| [Gitleaks](https://github.com/gitleaks/gitleaks) | Start here | MIT scanner for secrets in files and git history; its author now ships security patches only. Test scanning a skill or app before publishing, false positives on examples and blocking a planted key. |
| [The Update Framework](https://theupdateframework.io/) | Compare | Specification for signed index metadata that resists rollback and supports key rotation and revocation; Python and Go implementations are maintained. One of its keys must stay online. Test revoking a release. |
| [Sigstore / Cosign](https://github.com/sigstore/cosign) | Compare | Sign and verify published skills and apps. Keyless signing needs a GitHub, Google or Microsoft login and Sigstore's public services unless someone runs their own; key-based signing avoids both. Review and secret scanning remain necessary. |
| [Betterleaks](https://github.com/betterleaks/betterleaks) | Compare | MIT successor from the Gitleaks maintainers, still at release candidates, with fewer false positives and optional live checks of found secrets. Compare findings with Gitleaks; keep live checks off in automated review. |
| [MCP Registry](https://modelcontextprotocol.io/registry/about) | Reference | Official registry of MCP servers, still in preview in November 2026, with ownership checks on names. Read it for index fields and name verification; do not depend on it. |

[Unit 42 (June 2026)](https://unit42.paloaltonetworks.com/openclaw-ai-supply-chain-risk/) found five malicious skills in OpenClaw's public registry that had passed its scanners. Test skills that pass a scanner, not only ones that fail.

## Service connectors and commerce

Used in [Phase 3](roadmap.md#phase-3-connected-services) and [Phase 4](roadmap.md#phase-4-people-and-markets).

Can one app perform the same task with two independent providers? A marketplace is a likely early service. For rides, compare quotes, book with the chosen company and handle cancellation.

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [OpenAPI](https://spec.openapis.org/oas/latest.html) | Start here | Version 3.2.1 dates to 10 Sep 2026. Import documented HTTP APIs and keep 3.0/3.1 compatibility. Validate input/output, version operations and keep features specific to each service provider. |
| [MCP](https://modelcontextprotocol.io/specification/2026-07-28) | Start here | Use the 2026-07-28 revision to discover and call structured tools. Test a thin MCP facade over the EVY gateway, compatibility with older revisions, authorization and untrusted tool output. Use a separate schema for commerce. |
| [Arazzo](https://spec.openapis.org/arazzo/latest.html) | Start here | OpenAPI Initiative format for multi-step API workflows: ordered steps, inputs, success criteria and outputs. Version 1.1.0, 17 May 2026. Test saving a quote-and-book connector as a workflow, replaying it without a model and detecting a service provider's API changes. |
| [WebMCP](https://github.com/webmachinelearning/webmcp) | Compare | Structured in-page tools. Chrome and Edge origin trials are reported in implementation status. Test supported browsers and participating pages; not a backend connector replacement. |
| [UCP](https://ucp.dev/) | Compare | Retail checkout. Evolving specification for merchant discovery, cart, checkout and orders. Check current version, supported verticals and live merchant availability. Do not assume hotel, food or mobility coverage. |
| [ACP](https://www.agenticcommerce.dev/) | Compare | Retail checkout protocol, Apache 2.0 specification per project. Test merchant-of-record flow, order status and delegated payment with a willing merchant. |
| [Poppy (Personal Agent Protocol)](https://personalagentprotocol.org/docs/1.0/spec) | Compare | Single-vendor protocol. Sierra [announced 1.0](https://sierra.ai/blog/releasing-poppy) on 13 Nov 2026 and reports Shopify merchant rollout. Discover participating businesses and permitted integration routes. Test actual access, consent and scope. |
| [Arazzo Runner](https://github.com/jentic/arazzo-engine) | Compare | Apache-2.0 Python library that runs Arazzo workflows; pre-1.0, with no commits since June 2026. Compare with Respect for replay without a model, credential injection and maintenance. |
| [OAuth 2.0](https://www.rfc-editor.org/info/rfc6749/) | Complement | Use delegated authorization, not shared passwords. Follow RFC 9700 and native-app guidance; verify scopes, PKCE, token storage and revocation. |
| [AP2](https://ap2-protocol.org/) | Complement | Candidate protocol for recording payment consent. Test expiry and provider support alongside EVY's transaction records. A separate payment provider moves the money. |
| [Redocly Respect](https://redocly.com/docs/cli/commands/respect) | Complement | MIT-licensed command that runs Arazzo workflows with real requests and checks their success criteria. Test that 1.1 files run, replay against a service provider's sandbox and measure memory on a low-memory ARM board. |
| [OpenRPC](https://spec.open-rpc.org/) | Complement | Interface description for JSON-RPC 2.0 APIs, the format of EVY's own gateway; version 1.4.1, February 2026. Arazzo cannot reference it. Test generating a description from the gateway's methods and validating requests and replies against it. |
| [Playwright](https://playwright.dev/) | Fallback | Phase 3 fallback when a provider permits browser automation and offers no suitable structured interface. |
| [Appium](https://appium.io/) | Fallback | Phase 3 fallback when other permitted routes cannot complete the task. Test on a supported device with the provider's permission. |

Security: [RFC 9700](https://www.rfc-editor.org/info/rfc9700/). Browser status: [WebMCP implementation matrix](https://github.com/webmachinelearning/webmcp/blob/main/implementation-status.md). For commerce scope, compare [November 2026 third-party protocol overview](https://cartforagents.com/guides/agentic-commerce-protocols) with primary specs; this is a commercial guide, not a conformance test. UCP and ACP cover retail checkout; the closest fit for the common booking interface is [Beckn 2.0](#identity-and-listings).

## Payments

Used in [Phase 3](roadmap.md#phase-3-connected-services) and [Phase 4](roadmap.md#phase-4-people-and-markets).

Can a buyer pay a seller once, through a payment provider either side chose, with fees and refund terms shown before approval?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Stripe Connect](https://docs.stripe.com/connect) | Start here | EVY's current payment provider. Test charges where the seller's own Stripe account receives the money and pays the fees, with no fee to EVY. Any Stripe platform holds a long-lived secret key, and some charge types make the platform liable for disputes. |
| [PayTo](https://www.auspayplus.com.au/solutions/payto) | Compare | The payer approves a PayTo agreement in their banking app. A PayID identifies an account. Test payments and refunds through a participating provider and check its dispute process. |
| [Open Payments](https://openpayments.dev/) | Compare | Open API standard (Apache-2.0, v1.5.1, November 2026) where each side keeps its own account provider and grants carry amount and time limits. Few account providers support it yet. Test limits and revocation. |
| [Stripe shared payment tokens](https://docs.stripe.com/agentic-commerce/concepts/shared-payment-tokens) | Restricted | Scoped, revocable token for purchases made by an assistant, which ACP uses for delegated payment. Preview only, not available in Australia, and both sides need Stripe. |

Compare how AP2 records approval with how the chosen payment provider authorizes, captures and refunds a payment. Test whether buyers and sellers can use their preferred providers and see the fees before confirming.

## Calendars

Used in [Phase 4](roadmap.md#phase-4-people-and-markets).

Can two people find a time that suits both without seeing each other's calendar entries, and stop sharing later?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [iCalendar free/busy](https://www.rfc-editor.org/info/rfc5546/) | Start here | The standard busy-time object (VFREEBUSY), with request and reply messages that can travel by email. Test working out busy periods locally and sending only those to the other person's EVY. Check recurring events, time zones, expiry and revocation. |
| [JMAP for Calendars](https://datatracker.ietf.org/doc/draft-ietf-jmap-calendars/) | Compare | JSON calendar API with a busy-period query; approved but not yet published as an RFC. Compare permissions, payload size and client support with CalDAV. |
| [CalDAV](https://www.rfc-editor.org/info/rfc4791/) | Complement | Standard way to read the user's own calendar with permission, with busy-time queries on the server. Test read-only credentials, revocation, and whether responses leave out event titles and locations. |
| [Radicale](https://radicale.org/v3.html) / [Baïkal](https://github.com/sabre-io/Baikal) | Complement | Self-hostable GPL-3.0 calendar servers to test against. Radicale has a free/busy-only permission but only part of the scheduling standard. Test two people end to end and revoking access. |
| [Google Calendar](https://developers.google.com/workspace/calendar/api/v3/reference/freebusy/query) / [Microsoft Graph](https://learn.microsoft.com/en-us/graph/api/calendar-getschedule?view=graph-rest-1.0) | Restricted | Proprietary busy-time endpoints. Google caps an unverified app at 100 new users unless each user registers their own; Microsoft's excludes personal accounts and can return event subjects. Test per-user setup and which fields come back. |

## Identity and listings

Used in [Phase 4](roadmap.md#phase-4-people-and-markets).

Can two independently built apps read the same seller's listing? Test identity separately. Can a driver share proof of eligibility while keeping the ID document private? After losing a phone, can the owner recover both account access and the keys to their encrypted backup?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Beckn 2.0](https://github.com/beckn/protocol-specifications-v2) | Start here | Evaluate 2.0 LTS. The v2 repository marks v1 end of support. Test catalogue discovery, signed requests, callbacks, fulfilment and support between independent nodes. Verify domain profile compatibility. Spec text is CC BY-NC-SA 4.0; confirm terms for commercial use. |
| [Freenet](https://freenet.org/) | Start here | Peer-to-peer network that hosts shared state without a central server. Use contracts (Freenet's term for the code that governs a piece of shared state) for catalogues such as items for sale, drivers and restaurants. Test availability while the publisher is offline, write rules, abuse handling, publisher key recovery and node footprint on small hardware. Compare catalogue discovery with Beckn. |
| [OpenID4VP](https://openid.net/specs/openid-4-verifiable-presentations-1_0.html) / [OpenID4VCI](https://openid.net/specs/openid-4-verifiable-credential-issuance-1_0.html) | Start here | Final standards (2025) for presenting and issuing credentials. Test presenting one eligibility claim, such as "licence valid", proving the holder owns it, and deciding which issuers to trust. |
| [Passkeys (WebAuthn)](https://www.w3.org/TR/webauthn-3/) | Start here | W3C Recommendation, August 2026. Keys stay on the device or sync through the phone's platform; EVY stores only public keys. Test pairing a replacement phone after a loss, signing in from a second device, and unlocking a local encrypted backup. |
| [ISO mobile driving licence](https://github.com/openwallet-foundation/multipaz) | Compare | Mobile driving licence standard (ISO/IEC 18013-5). The link is Multipaz, an Apache-2.0 implementation that also covers SD-JWT VC and OpenID4VP. Test in-person and online checks. Support from Australian issuers is unverified. |
| [SLIP-39](https://github.com/satoshilabs/slips/blob/master/slip-0039.md) | Compare | Splits a secret into word-list shares held by people the user trusts. Test splitting a device-held backup key among guardians, recovering with enough shares and no server, losing a share, and collusion. |
| [W3C Verifiable Credentials](https://www.w3.org/TR/vc-data-model-2.0/) | Complement | 2.0 W3C Recommendation (May 2025); the [overview](https://www.w3.org/TR/vc-overview/) describes the credential data model. Check which claims a trusted issuer provides and which the user can share individually. Compare with SD-JWT VC and mobile driving licences as other credential formats that can be presented through OpenID4VP. |
| [A2A](https://a2a-protocol.org/) | Complement | For one person's EVY negotiating with another's. Version 1.0.1 covers agent discovery and delegated tasks. Test interoperability, asynchronous updates and cancellation with independent agents. Use deterministic APIs for predictable transactions. |
| [SD-JWT VC](https://datatracker.ietf.org/doc/draft-ietf-oauth-sd-jwt-vc/) | Complement | Credential format that discloses only the chosen claims; an IETF draft close to approval. Test disclosing only "licence valid", status checks and issuer keys. |
| [FIDO Credential Exchange](https://fidoalliance.org/specs/cx/cxf-v1.0-ps-20250814.html) | Complement | Standard format (2025) for moving passkeys between credential managers; Apple supports export and import from iOS 26. Test moving a passkey between two managers. |
| [Solid Protocol](https://solidproject.org/ED/protocol) | Reference | Editor draft 0.12.0, modified Oct 2026. User-controlled data stores and scoped access. Study revocation and minimal disclosure across two implementations. No guarantee against downstream copying, and no calendar or free/busy support. |
| [ActivityPub](https://www.w3.org/TR/activitypub/) | Reference | Federated activity and content updates. Test whether a shared host can still serve a listing when the seller's device is offline. Evaluate reputation and payment separately. |

See the [A2A 1.0.1 release](https://github.com/a2aproject/A2A/releases) (May 2026). [India Economic Survey 2024-25](https://www.indiabudget.gov.in/budget2025-26/economicsurvey/doc/eschapter/echap08.pdf) documents adoption of ONDC, India's government-backed open commerce network built on Beckn; [distributed transaction network study](https://doi.org/10.1016/j.infsof.2026.108016) (2026) examines governance; [Business Standard](https://www.business-standard.com/companies/news/ondc-ecommerce-failure-struggles-india-125050501101_1.html) (May 2025) reports poor UX and fading incentives. Test service provider economics and support alongside protocol conformance.

## Home devices

Used in [Phase 5](roadmap.md#phase-5-connected-devices).

Can EVY control a permitted device offline and tell whether a command succeeded?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Home Assistant](https://www.home-assistant.io/) | Start here | Local-first home automation with many integrations; runs on the user's existing install, not the EVY device. Release listed on 28 November 2026: 2026.11.3. Test authorized entity control, offline operation and safe state handling; avoid exposing full admin access. |
| [Matter](https://csa-iot.org/all-solutions/matter/) | Complement | Smart-home interoperability standard. Check actual device types and controller support, commissioning, Thread requirements and multi-admin behaviour. Not a universal car or appliance protocol. |
| [MQTT](https://mqtt.org/) | Complement | Lightweight messaging for existing devices. Compare integrations for broker permissions, offline behaviour and stale messages. Use a separate schema for device commands and state. |

## Phones

Used in [Phase 3](roadmap.md#phase-3-connected-services) and [Phase 6](roadmap.md#phase-6-everyday-computing).

Which calls, messages and essential services can EVY complete on a stock phone, and which platform restrictions stop the rest?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Android default roles](https://developer.android.com/reference/android/app/role/RoleManager) | Start here | With the user's consent, an app can become the home screen, dialer and SMS app. The built-in dialer still handles emergency calls, and apps cannot capture call audio. Test calls, messages, a screen reader and large text on a stock phone; log every refused task. |
| [Asterisk](https://github.com/asterisk/asterisk) / [FreeSWITCH](https://github.com/signalwire/freeswitch) | Start here | Open-source phone servers for the Phase 3 phone-call route; a provider still supplies the phone number. Test a booking call to a willing restaurant: saying it is an AI first, speech delay, reading back the booking and handing over to the user. |
| [Twilio Voice](https://www.twilio.com/docs/voice) | Compare | Paid calls and phone numbers. Test streamed-audio delay, number registration rules and cost per completed booking against a self-hosted phone server. |
| [KISS launcher](https://github.com/Neamar/KISS) | Complement | GPL-3.0 search-first Android launcher under 500 KB. Test it as the base for an EVY home screen: search, contacts, a screen reader and large text. |
| [whisper.cpp](https://github.com/ggml-org/whisper.cpp) / [Piper](https://github.com/OHF-Voice/piper1-gpl) | Complement | Local speech to text (MIT) and text to speech (GPL-3.0-or-later; each voice has its own licence). Test accuracy, delay and RAM on a phone and a 2 GB board. |
| [iOS default apps](https://developer.apple.com/documentation/callkit/preparing-your-app-to-be-the-default-calling-app) | Restricted | Since iOS 18.2 a person can choose a default calling or messaging app, but not a replacement home screen. Test App Intents and Shortcuts as the iPhone route. |
| [Android AppFunctions](https://developer.android.com/ai/appfunctions) | Restricted | Experimental Android 16 feature that lets apps offer functions to an assistant. Only system assistants may call another app's functions. Test offering EVY's own functions; record tasks that need a system-level caller. |
| [Mobilerun](https://github.com/droidrun/mobilerun) | Restricted | MIT agent, formerly Droidrun, that drives Android apps through the accessibility service. Check whether the intended workflow complies with [Google Play's accessibility policy](https://support.google.com/googleplay/android-developer/answer/10964491) and the service provider's terms. |

EVY identifies itself as AI at the start of a call. Regional requirements differ. See the [FCC's 2024 ruling](https://docs.fcc.gov/public/attachments/FCC-24-17A1.pdf) and [Article 50 of the EU AI Act](https://eur-lex.europa.eu/eli/reg/2024/1689/oj/eng). Test the restaurant booking workflow through a phone service and record where a person needs to take over.

## EVY hardware

Used in [Phase 7](roadmap.md#phase-7-evy-hardware).

Which complete home device can run the Phase 1 assistant for a $50 purchase price? Which phone supports EVY's everyday tasks, including handoffs to Wallet and banking apps?

| Tool or protocol | Evaluation status | What it is and what to test |
| --- | --- | --- |
| [Raspberry Pi 5](https://www.raspberrypi.com/news/price-increases-for-2gb-raspberry-pi-4-and-raspberry-pi-5/) / [Zero 2 W](https://www.raspberrypi.com/products/raspberry-pi-zero-2-w/) | Start here | Official prices after the October 2026 rise: Pi 5 with 1 GB \$45, with 2 GB \$77.50; Zero 2 W (512 MB) \$15. Test idle watts at the wall, a 0.5B and a 1.5B model through llama.cpp, and the runtime alone on a Zero 2 W. |
| [GrapheneOS on Pixel](https://grapheneos.org/) | Start here | Hardened Android for Pixel phones; a Pixel 10a costs $499 with seven years of updates, and Motorola phones are expected in 2027. Test EVY as the home screen, dialer and SMS app, and each essential service. |
| [Orange Pi Zero 3W](https://www.cnx-software.com/2026/04/15/orange-pi-zero-3w-an-allwinner-a733-sbc-in-raspberry-pi-zero-form-factor/) / [RK3588 boards](https://github.com/airockchip/rknn-llm) | Compare | The Orange Pi Zero 3W (4 GB) was listed at $50 for the board alone in April 2026, without mainline Linux support. RK3588 boards run models on a built-in accelerator through Rockchip's closed runtime. Test idle watts and that runtime against llama.cpp. |
| [Used thin client](https://computingforgeeks.com/best-used-thin-client-homelab/) | Compare | The x86 comparison. Refurbished Dell Wyse 5070 units sold for \$40 to \$70 in 2026 with power supply and storage, and idle at about 2.7 W. Test model speed, idle watts and whether used units stay available. |
| [Fairphone with /e/OS](https://www.fairphone.com/) | Compare | Repairable phone sold with /e/OS for €699 (November 2026), with software support stated to 2033. Test banking, payments and passes on the candidate device. |
| [Linux phones (Nura)](https://nura.eco/) | Compare | Mobile Linux removes Android's limits on what an app may do but lacks most banking apps. postmarketOS became Nura in September 2026. Test calls, SMS and emergency calls with a local carrier first. |
| [exo](https://github.com/exo-explore/exo) / [llama.cpp RPC](https://github.com/ggml-org/llama.cpp/tree/master/tools/rpc) / [Petals](https://github.com/bigscience-workshop/petals) | Reference | Distributed inference. exo is active but CPU-only on Linux; llama.cpp's RPC mode is labelled insecure; Petals has had no release since 2023. Keep any of them on a trusted network. |
| [Play Integrity](https://developer.android.com/google/play/integrity/verdicts) | Restricted | Android exposes several device integrity verdicts. A banking or payment app can require a particular verdict. Test essential apps on each candidate operating system and record which tasks work. |
