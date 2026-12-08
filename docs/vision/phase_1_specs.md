# [Phase 1](phase_1.md) technical capabilities

| Capability | Needed for | Provided by |
| --- | --- | --- |
| Packaged installer with Pi bundled, per platform | One-click install | EVY |
| Process supervisor that starts the saved runtime when EVY opens, health-checks it, restarts it and stops it when EVY closes | Every criterion | EVY |
| Device pairing, remote reachability and revocation | Pair another device | EVY |
| Shared ACP sessions for clients, paired hosts and the local runtime | Run work locally or on either host | EVY |
| Session view in each client that sends requests to the host and streams the runtime's replies, tool activity, files and approval prompts | Tasks across devices | EVY |
| Channel consumers for WhatsApp and email with sender linking, access rules and duplicate handling | Link two channels | Runtime |
| Schedule tool: an MCP server that keeps my schedules, sends each due prompt back to the active runtime and records run history | Recurring tasks | EVY |
| Tools for web search, page fetch, browsing, files and document output | Tasks | Runtime |
| MCP connections to a calendar or notes account, with sign-in | Calendar or notes in a task | Runtime |
| A local model for simple tasks | Simple tasks offline, complex tasks | EVY |
| Model provider sign-in, model selection and fallback | For complex tasks | Runtime |
| Usage ledger: one row per turn with model, provider, tokens, estimated cost and sign-in type, plus plan usage before and after | See provider and costs | EVY |
| Tool permissions and approvals | All tool use | Runtime |
| Save conversations and memory across restarts | Resume a task | Runtime |
| Copy completed conversation turns between hosts | Continue on another device | EVY |
| Setup steps opened from the conversation (channel linking, account and provider sign-in), with **Configure** in Settings as the fallback into the active runtime's native setup | Channels, accounts, providers | EVY |
| Runtime selection: saved choice, setup recipes, Hermes download and a switch sequence with rollback | Switch runtime | EVY |

```mermaid
flowchart LR
    client["EVY client<br/>paired device"]
    peer["Paired EVY host"]
    messaging["WhatsApp · email"]
    subgraph device["Host device"]
        subgraph host["EVY host"]
            supervisor["Supervisor<br/>pairing · session view · runtime selection"]
            schedules["Schedule tool<br/>MCP server"]
            ledger["Usage ledger"]
        end
        subgraph runtime["Active runtime: Pi or Hermes"]
            agent["Agent<br/>conversations · tools · approvals"]
            consumers["Channel consumers<br/>EVY's Pi extension or Hermes gateway"]
        end
        local_model["Local model"]
    end
    accounts["Calendar · notes<br/>MCP servers"]
    provider["Model provider"]

    client -->|"ACP over Iroh"| supervisor
    peer <-->|"ACP over Iroh · either host can initiate"| supervisor
    supervisor -->|"ACP over stdio"| agent
    messaging <-->|"my messages and EVY's replies"| consumers
    supervisor -->|"starts · health-checks · restarts"| runtime
    consumers -->|"wake"| agent
    agent -->|"create · list · pause · remove"| schedules
    schedules -->|"due prompt, marked as scheduled"| agent
    agent -->|"usage of each turn"| ledger
    ledger -->|"plan usage"| provider
    agent --> local_model
    agent --> provider
    agent --> accounts
```

## Schedule tool

EVY's host keeps my schedules and offers them to the active runtime as an MCP server, so one list works with Pi and Hermes.

- **Tools.** `schedule_create`, `schedule_list`, `schedule_pause`, `schedule_resume`, `schedule_remove` and `schedule_run_now`.
- **Prompts only.** A schedule stores when to run, a prompt and where to send the reply. It never stores a shell command or a script.
- **Firing.** When a schedule is due, the host sends its prompt back to the active runtime over the local ACP session. The runtime runs it under its own permissions. The host executes nothing itself.
- **Marked as scheduled.** A fired prompt arrives labelled as a scheduled task, not as a message from me. A scheduled run cannot create or change schedules. The host enforces this, because Pi cannot tell the two apart.
- **Missed runs.** The host records each due time once. If EVY was closed on every host, the first one I open asks me whether I still want it.
- **One list.** The starter profiles leave out `pi-schedule` and switch off Hermes's built-in cron tool. Schedules stay in the host when I switch runtime.
- **History.** The host logs each run with its due time, start time and result.

## Pi and Hermes

EVY ships with Pi and starts it on first launch. Hermes is the second runtime, downloaded when I first switch to it. Only one profile is active at a time.

- **Pi** is the bundled default. Its MIT licence can ship inside GPL-3.0-only EVY, its TypeScript SDK and RPC mode match EVY's stack, and its core is small, with channels added as extensions.
- **Hermes** is optional. It is also MIT licensed, and its messaging gateway and profiles are built in, so fewer plugins need pinning.

Each runtime ships with a starter profile that covers the completion criteria using native features and plugins.

| Capability | Pi | Hermes |
| --- | --- | --- |
| Recurring work | Connect EVY's [schedule tool](#schedule-tool) in Pi's MCP configuration with `"exposure": "direct"`. Install no scheduler extension. Test that the ACP adapter preserves the scheduled prompt’s origin and Pi’s queue behaviour. [Pi MCP](https://docs.pi.dev/latest/mcp) · [Pi RPC](https://docs.pi.dev/latest/rpc) | Connect EVY's schedule tool under `mcp_servers` and switch off the built-in cron tool. Test scheduled prompts against the same Hermes profile through its ACP endpoint. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes API server](https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server) |
| Channels | Load EVY's channel extension for WhatsApp and email. No published package fits, see [Channels and schedules](#channels-and-schedules). Verify that the linked sender can continue the same quiz after restart. [Pi extensions](https://docs.pi.dev/latest/extensions) · [WhatsApp-Pi](https://pi.dev/packages/whatsapp-pi) | Configure WhatsApp and email in the messaging gateway. Check sender pairing, cross-channel replies and a reply sent while the gateway restarts. [Hermes messaging](https://hermes-agent.nousresearch.com/docs/user-guide/messaging) |
| Model routing | Select providers in Pi. A virtual model can choose the underlying model per request. [Pi virtual models](https://docs.pi.dev/latest/virtual-models) | Configure the profile's model, provider and fallback. [Hermes models](https://hermes-agent.nousresearch.com/docs/user-guide/configuring-models) |
| Tools, approvals and accounts | Load extensions and connect an MCP server in Pi. Use Pi's tool settings and any approval extension chosen for the profile. [Pi extensions](https://docs.pi.dev/latest/extensions) · [Pi MCP](https://docs.pi.dev/latest/mcp) | Enable built-in toolsets, plugins and MCP servers in the Hermes profile. Configure its native approvals and sign in to each service there. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |
| Conversations and memory | Pi owns sessions. Trial a Pi memory extension if recall across conversations is needed. [Pi documentation](https://docs.pi.dev/) | The profile holds conversations, memories and gateway state. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

When a capability is missing, try another runtime plugin or MCP integration and document the gap in that profile.

## Host and installation

The host is a small supervisor around the runtime. It starts the saved runtime when EVY opens, checks its native interface responds, restarts it after a crash and stops it cleanly when EVY closes. It also runs pairing, the [schedule tool](#schedule-tool) and the runtime switch.

- **Foreground only.** A host works while EVY is open in the foreground, on a computer or a phone.
- **Computer.** One installer contains EVY, Pi and the pinned starter-profile plugins.
- **Phone.** A phone is always a client. Whether it can also be a host is open. App store rules limit downloading executables such as Hermes. A phone that cannot host needs a paired computer or home device.
- **Pi process.** The host starts Pi from its configuration files, with no terminal or sign-in. Pi calls the model only during a turn, and one process uses about 125 MB. Closing Pi's input during a turn cancels the turn, so the host waits for the turn to finish before it stops Pi.

For memory profiles, we want to target these, excluding model & weights:
- Native tools or remote browser: 1 GB RAM, 0.5 CPU
- Local browser: 2 GB RAM, 1 CPU

With a local Chromium browser and one CPU, a short lookup fits in 1 GB. Multi-page research is killed for memory there. It needs 1.5 GB with low-memory flags and peaks near 1.2 GB.

## How devices connect

I can pair two hosts, or a client with a host, on my Wi-Fi or over the internet without creating an account or configuring my router.

| Step | What EVY does |
| --- | --- |
| Find the host nearby | Use mDNS / DNS-SD on the same Wi-Fi. iOS asks for local network access. |
| Connect | The host shows a QR code with its public key. The client dials that key with Iroh, connects directly when possible and otherwise uses a relay. The host uses the Node.js bindings and the phone apps use Swift or Kotlin. |
| Remove a device | The host removes its key from the paired list and refuses its next connection. |

This approach was tested and validated on a phone connecting into a corporate laptop. Phone took 1s to come online and 0.6s to dial, a round trip took 247 ms through the relay and 43 ms direct.

## Session protocol

Agent Client Protocol (ACP) is EVY’s sole session protocol. Phase 1 starts with upstream ACP v1. Roles belong to each connection. A client opens a session on a host. Two paired hosts can each open a session on the other, even while handling an incoming request. Between devices, carry ACP messages on an authenticated Iroh stream. On the same host, carry them over stdio to the runtime’s ACP endpoint. EVY manages pairing and revocation. [ACP message flow](https://agentclientprotocol.com/protocol/v1/overview) · [ACP transports](https://agentclientprotocol.com/protocol/v1/transports)

Start with standard ACP for prompts, streamed replies, tool activity, permission requests and cancellation. Use `hermes acp` and a pinned Pi ACP adapter with EVY’s starter profiles. Forward each permission option’s label and ID and return the exact ID selected. Hermes can give “this session” and “always” distinct IDs with the same permission kind. [Hermes ACP](https://hermesagent.com/docs/user-guide/features/acp) · [Hermes permission options](https://github.com/NousResearch/hermes-agent/blob/5736dd0e/acp_adapter/permissions.py#L34-L52) · [Pi ACP adapter](https://github.com/svkozak/pi-acp/tree/69377cb5f21f0564624fc7925d5f6c098ce27017)

Extend ACP only where the interoperability test exposes a gap. Two candidates are replay from the last event a peer received, with an explicit reset if history expired, and announcing a staged file by opaque ID so the peer can fetch its bytes on a separate stream and resume from an offset. Advertise optional extensions during ACP initialization and use namespaced metadata or methods. A host can provide replay from its own journal while its connection to the runtime stays open. Propose reusable changes upstream through ACP’s Request for Dialog process, starting with the existing cursor proposal. If EVY needs a change to ACP itself, it can maintain an ACP fork and test it against upstream v1 clients and runtime adapters. [Extension rules](https://agentclientprotocol.com/protocol/v1/extensibility) · [Session cursor proposal](https://github.com/agentclientprotocol/agent-client-protocol/blob/main/docs/rfds/session-cursors.mdx) · [Contribution process](https://agentclientprotocol.com/rfds/about)

**First test.** Connect a client to one host, then have two paired hosts start work on each other with Pi and Hermes. Drop one peer connection while an approval is pending. Reconnect, answer once and verify the correct tool ran once with the selected scope. Check that a peer using standard v1 can still prompt and cancel when it has advertised no EVY extensions. For peers offering replay, verify recovery of missed updates. Interrupt a download for a file announced after its turn ended and check that resuming produces the original bytes. The [earlier session experiments](#what-the-chat-shows) measured runtime behaviour and Iroh file transfer. ACP interoperability still needs this test.

## How a conversation moves between hosts

When a turn finishes, EVY copies the user message, reply, and any tool calls and results as one ordered block. If both hosts worked at once, each model sees its own turn first, while the chat sorts whole turns by time for display.

Both runtimes accept imported turns without calling the model, keep them across restarts, and can continue from copied history — including after shortening and across Pi ↔ Hermes for a completed text turn, a tool-call turn, a synced workspace file, and a turn cancelled mid-tool. Phase 1 assumes conversations continue cleanly across Pi and Hermes when switching runtimes or using hosts on different runtimes.

- **Whole turns only.** A turn is copied and ordered as one block. Sorting individual entries by time would separate tool calls from their results.
- **Tool names stay as written.** GLM 5.3 accepts the other runtime's tool names verbatim.
- **Workspace files.** A file created on one host is copied with the turn, and paths are remapped to the receiving host's workspace.
- **Pi.** The host restores each imported entry's real role before a model call. A tool result whose call was compacted away falls back to plain text.
- **Hermes.** The host waits for the active turn to finish before importing, because an import during a turn merges the two turns. It tracks rows by a stable message ID, because compaction rewrites row IDs.
- **Host-only state.** Summaries, system prompts, compaction records, and failed or cancelled replies stay on the host that created them. A mid-tool cancel is trimmed to the last settled reply before it is copied. Only the host that ran a turn records its cost.

<a id="open-sync-questions"></a>

### Needs investigation

- Verify replayed reasoning and tool calls with the Anthropic request format and other providers.

## What the chat shows

Each web or iOS client needs one chat component for both runtimes. I can send a message, answer an approval or cancel. The client uses the shared ACP session to display reply text, reasoning, tool activity, approval requests, files, errors and the end of a turn. The observations below are from the native runtime experiments.

Both runtimes produce the same sequence of event types, apart from files. Pi reports a file when the write tool finishes. Hermes delivers its path after the turn ends, so the client still accepts an attachment then.

| In the chat | Pi | Hermes |
| --- | --- | --- |
| Reply and tool activity | RPC streams text and tool events. `agent_settled` ends the turn. | The plugin reads reply text from `on_stream_delta`, tool activity from tool hooks and the turn outcome from `on_session_end`. This avoids duplicate progress messages. The host still needs to strip `MEDIA:` tags and leading blank lines from the raw reply. |
| Approval | The approval extension offers yes or no. | The plugin offers once, this session, always or deny. The client displays the choices supplied by the runtime. |
| File | The host infers a path from a successful `write` or `edit` call. | The plugin receives a path on the host. |
| Cancel | The host sends RPC `abort`, which interrupts a running command. | The host sends `/stop` to the gateway, which stops a running command and closes the model connection of a streaming reply. |

A scripted pass on 3 December 2026 (`spikes/chat-display-files`) measured the three display questions.

Both clients can show native reasoning, a failed turn and a tool card from one reducer. Pi streams tool arguments as they arrive. Hermes sends the whole argument object when the tool starts. Pi leaves an inline `<think>` block in the reply. Hermes lifts that block into reasoning. A dropped stream after some reply text fails the Pi turn and completes the Hermes turn. A truncated tool-argument stream fails Pi immediately. Hermes retries, then says no visible answer was produced, and the host records that as one failed turn.

Files a Pi shell command creates come from a workspace diff after `bash`, plus an `attach_file` tool when the model calls it. Diffing 1,000 files took about 5 ms. A failed command reports nothing. A symlink that leaves the workspace is rejected. The host keeps one copy of each path and hash, because the model may forget to attach a file the diff can still see.

In the file-transfer experiment, the host staged a file named by Hermes and served it by opaque ID. An 8 MiB download on a second Iroh stream left the chat stream open. The staged copy survived deletion of the source and the download resumed from a byte offset. The host refused `/etc/hosts` and a symlink to it.

### Needs investigation

- Do Hermes's session-wide and permanent approvals work?
- What changes in Hermes's smart approval mode?
- Do Hermes hooks and adapter calls arrive in a consistent order across threads?
- How does a client recover missed events after reconnecting?
- Swift `IrohLib` on the iOS Simulator (iPhone 17, iOS 26.5) still needs to exchange ACP messages with the host over Iroh. The transport test connected two containers using `@number0/iroh` 1.2.0. ACP interoperability on that link still needs testing.

## Channels and schedules

A channel needs a running consumer that can wake the agent. An MCP server that lets the agent read a mailbox during a turn only covers the read. The consumer runs only while EVY is open on its host. Test incoming delivery with EVY open on the host and no paired client connected. Schedules are kept by EVY's [schedule tool](#schedule-tool), not by the runtime.

- **Channels belong to the runtime.** Each runtime links WhatsApp and email itself and keeps the credentials. EVY does not copy them between runtimes or hosts.
- **One connection per host.** A WhatsApp number or mailbox is linked on one host at a time. Linking it on a second host moves it there, so two hosts never answer the same message.
- **Paired devices use that connection.** A channel message becomes a turn on the host that holds the channel, and [completed turns are copied](#how-a-conversation-moves-between-hosts) to my other devices. Another host can link its own channel but does not have to.
- **EVY closed.** A channel is quiet while EVY is closed on its host. WhatsApp holds my messages until I open EVY there again. Mail waits in the mailbox, though Hermes skips it today, as noted below.
- **Switching runtime resets channels.** The host logs the previous runtime's channels out when a switch commits, and I link them again in the new runtime. See [Switch sequence](#switch-sequence).
- **Hermes runs channels in its gateway.** The host keeps the gateway running for the `evy` profile while EVY is open. WhatsApp links as a WhatsApp Web device through a [Baileys](tools.md#messaging) bridge. Email polls IMAP and sends by SMTP with a password.
- **Pi runs channels in an EVY extension.** While EVY is open, each host keeps a supervised Pi process running so it stays connected. The extension links WhatsApp with Baileys and reads email over IMAP. It hands each message from my linked sender to the host, which sends it into the main session the way it sends a scheduled prompt. Channel turns then use the same schedule tool, approvals and usage ledger as the EVY client.
- **Sender linking.** Each channel links one sender to me. A reply is matched to me and to the task before EVY acts. Email adds the mail provider's DMARC result as a check on the sender's domain. On Pi the extension applies both checks before it hands a message to the host.
- **Duplicates.** A resent reply must advance the quiz once. The Pi extension records handled message IDs on disk. Hermes records none across a restart.
- **Cross-channel.** A quiz asked on WhatsApp and answered by email needs both channels to resolve to the same conversation.
- **Scheduled replies.** A schedule stores the channel to reply on and fires on the host that holds that channel. On Pi the reply goes out through the extension's send tool. On Hermes it goes out with `hermes send --to <platform>:<chat_id>`. If the channel is not linked, the reply goes to the EVY client.
- **Scheduled prompts on Pi.** The host can fire a prompt while Pi is idle or during a turn. A prompt waiting behind a turn is lost if Pi stops, so the host keeps it until its run starts.

Read from source on 5 December 2026, with nothing run: Hermes at `5736dd0e`, `whatsapp-pi` at `502a88e3` and `@ai-outfitter/channels` at `274da693`.

- **`whatsapp-pi` cannot be used as packaged.** It answers each contact in a separate background session started with `noExtensions: true`. The approval extension is missing there, the host sees no usage, and my answer to a scheduled quiz lands in a session that never saw the question. Whether the schedule tool's MCP connection loads there is untested. It keeps its files under `~/.pi/agent/extensions/whatsapp-pi` and ignores `PI_CODING_AGENT_DIR`.
- **The Pi email package does not fit.** The email adapter in `@ai-outfitter/channels` speaks JMAP only, which leaves out Gmail. It turns every inbox message into a task, with no sender list or DMARC check.
- **Hermes email forgets what it has seen.** It keeps seen messages in memory and marks every message already in the mailbox as seen when it connects, so a reply that arrives while the gateway is down is skipped. It signs in with a password only, with no OAuth.
- **Hermes WhatsApp keeps handled messages in memory only.** Nothing stops a redelivered message being answered twice after a restart.
- **Both link WhatsApp the same way.** Hermes pins Baileys `7.0.0-rc13` and `whatsapp-pi` asks for `^7.0.0-rc14`. Both link with a QR code and store the link as a standard Baileys folder.

### Needs investigation

- Whether to adapt `whatsapp-pi` or write the Pi extension new. Its linking and replay protection are worth reusing either way.
- How to close the Hermes gaps for a reply sent during a restart and for duplicates: a patch, a plugin or a check in the host.
- How the schedule tool learns the channel I asked from on Hermes. The MCP call does not carry it.
- Send a scheduled reply to WhatsApp and to email on each runtime with EVY open on the host and no paired client connected.
- What a scheduled run may do when I am not there to approve it.
- How the host tells a schedule I asked for from one requested by content EVY read.
- Which host fires a schedule that replies in the EVY client when EVY is open on two, and how the list is shared between hosts.

## Tools and connected accounts

| Task | What the profile needs | Candidates |
| --- | --- | --- |
| Summarise emails | Mailbox read access during a turn | The email channel's mailbox, or an IMAP / JMAP MCP server |
| Check flight schedules | Web search and page fetch. A browser for pages that need rendering. | Runtime web tools, [Playwright](https://playwright.dev/) locally, [Browserless](https://github.com/browserless/browserless) remotely |
| Quiz me | Conversation state, channels and EVY's schedule tool | Native, plus the schedule tool |
| Design a presentation | File writing, a slide format I can open, delivery to the client or as a channel attachment | Runtime file tools. Format to be chosen. |
| Research | Search, fetch and a long turn that reports sources | Runtime web tools |
| Calendar or notes | MCP server with account sign-in | CalDAV for calendars. Notes server to be chosen. See [Calendars](tools.md#calendars). |

- **Approvals on Pi.** By default Pi runs tools without asking, including shell commands, so the Pi starter profile needs an approval extension. Its question reaches the host and a denial blocks the command.
- **Tool list on Pi.** Pi sets its tool list when it starts, so a newly connected tool is available after Pi restarts.

### Needs investigation

- How a runtime on my computer uses the browser and apps I am already signed in to for WhatsApp, email, calendar and notes, and which operating system permissions that needs.
- Which calendar and notes MCP servers to pin, and whether each signs in without me copying keys.
- Which approval settings give the fewest prompts while still asking before a send or a purchase.

## Models, providers and costs

- **Providers.** I sign in to a model provider through the runtime. Pi can route per request with a virtual model. Hermes sets a model, provider and fallback per profile.
- **Local model.** Required on every host. A simple task runs offline on a local model. Using the latest Apple models will be ideal but we can also serve Gemma 4 E2B and Qwen3.5 2B with [llama.cpp](tools.md#models-and-costs) but they tend to often hallucinate.
- **Classifier and Routing** [EmbeddingGemma-300m](tools.md#models-and-costs) can pick the model for each request and match a request to a skill. It runs on iOS and Android. Scored 63% on first test which is not great but the beefier models were too slow. Consider AFM models too.
- **Costs.** The host keeps a usage ledger with one row per turn: task, what started it (me, a schedule or a channel), runtime, model, provider, tokens, estimated cost and sign-in type (plan, pay per use or local). Neither runtime totals a calendar month, and a month can span a runtime switch.
- **Plan usage.** Before and after a turn, the host reads how much of each plan limit is used and when it resets, and keeps the answer for a minute. A task's share is the difference.
- **Estimates.** Dollar figures are list-price estimates. EVY never shows plan usage as money spent. It reports a model with no known price as unpriced, not $0.

What each tool reports

| | Pi 1.7.0 | Hermes 0.23.5 | Claude Code |
| --- | --- | --- | --- |
| Model in use | RPC `get_state`. With a virtual model, the latest assistant message. | `runtime` on each API response | In the `-p` JSON result |
| Cost of a turn | `usage.cost` on each `message_end` event | `estimated_cost_usd` on the session | `total_cost_usd` in the `-p` JSON result |
| Totals it keeps | One session | Rolling days, one figure | One session |
| Plan sign-in | Records list-price dollars | Marks ChatGPT "included", prices the rest | Plan limits or a monthly credit, open below |
| Local model | $0 | "unknown" | Not applicable |

- Plan limits come from undocumented endpoints: `api.anthropic.com/api/oauth/usage` for Claude and `chatgpt.com/backend-api/wham/usage` for Codex. No Grok equivalent turned up.
- Every tool prices the same way, tokens times a public price list. [models.dev](https://github.com/anomalyco/models.dev) is the list to bundle for models a runtime cannot price.
- [ccusage](https://github.com/ccusage/ccusage) reads the Pi, Hermes and Claude Code stores and can cross-check a monthly total. Its finest grain is a session and it reports no plan usage.
- Ruled out: the LiteLLM proxy (Postgres for any spend figure, 541 MB idle), tracing platforms (ClickHouse-class stacks) and provider usage APIs (admin key).

### Needs investigation

- Whether Claude Code under a plan draws on the 5-hour and weekly limits or a separate monthly credit. Reports conflict on a change announced for 15 June 2026.
- Whether the Claude endpoint reports a Fable limit, and where a Grok plan reports its limits.
- Whether each Claude Code bridge records usage in the runtime or only in Claude Code's own logs.
- How two hosts share the ledger.
- Known undercounts: Hermes sub-agent runs ([#92004](https://github.com/NousResearch/hermes-agent/issues/92004)) and Pi's pricing of OpenAI's dearer service tiers ([#12308](https://github.com/earendil-works/pi/issues/12308)).
- Fallback behaviour when the provider is disconnected.
- Tool-call accuracy of small local models on the Phase 1 tasks.
- How to raise routing accuracy from 63% to the 99% target, and whether Apple's on-device models route better than EmbeddingGemma-300m.
- Which local model fits a low-cost host. The smallest one in [tools](tools.md#running-models-locally) is 1.28 GB, and the 1 GB target leaves model weights out.

## Switching runtimes

EVY ships with Pi and starts it on first launch. I switch to Hermes by asking for it, in an EVY client or on a linked channel, or in **Settings** → Agent runtime. EVY then downloads, installs and configures Hermes with the proper settings. The host only acts on a request I make. Content the runtime reads during a task cannot trigger a switch.

### What EVY saves

EVY remembers one choice per host. After I select Hermes, the entire runtime preference is

```json
{
  "active_runtime": "hermes"
}
```

When the preference is absent, EVY uses the bundled `pi`. On later launches it starts the saved runtime.

### Setup recipes

EVY ships one setup recipe per runtime. Each recipe

- pins a tested runtime and the plugins its starter profile requires
- identifies the native setup and launch commands
- describes how to stop the runtime's background processes
- accounts for plugins that store files or register background workers outside the profile directory

EVY applies a recipe on first setup. Returning to a configured profile reuses my settings.

### Native configuration

| Choice | Native configuration | What **Configure** opens |
| --- | --- | --- |
| Pi | A dedicated Pi agent directory selected with `PI_CODING_AGENT_DIR` and a dedicated working directory for project-scoped extensions. | Pi's configuration and package commands in that environment. The profile supplies its scheduler, channels, model selection and MCP connections. [Pi environment](https://docs.pi.dev/latest/environment-variables) · [Pi extensions](https://docs.pi.dev/latest/extensions) |
| Hermes | A named Hermes profile such as `evy`. Target it explicitly with `hermes -p evy` when opening setup or operating the gateway. | The profile's native setup (`hermes -p evy setup`), model settings and messaging configuration. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

I change providers, tools, approval settings and MCP connections through **Configure**. The runtime and its plugins read those settings directly. I enter secrets through the runtime's or provider's sign-in flow.

### Switch sequence

```mermaid
flowchart TD
    request["I ask to switch"] --> same{"Target already active?"}
    same -- yes --> no_op["Do nothing"]
    same -- no --> prepare["1. Prepare the target while the current runtime keeps serving"]
    prepare -- fails --> keep["Current profile stays active"]
    prepare --> drain["2. Drain the current runtime, pause its triggers and consumers"]
    drain -- "shutdown unconfirmed" --> attention["Show which runtime needs attention, keep the other one's consumers stopped"]
    drain --> start["3. Start the target, check its native interface responds"]
    start -- fails --> restore["Stop the target, restore the previous selection and its services"]
    start --> commit["4. Save the selection, enable the target's session view and triggers, reset channels"]
```

| Step | What the host does |
| --- | --- |
| 1. Prepare | On the first switch to Hermes, download and install the pinned Hermes release and required plugins, then apply the Hermes starter configuration. On later switches, reuse the installation and native profile. Show download and setup progress and open native sign-in if needed. Keep the target's triggers and listeners disabled during setup. |
| 2. Drain | If I asked on a channel, say there that it needs linking again after the switch. Let an active turn finish, or let me cancel it through the current runtime. Stop accepting new inputs in that profile. Hold scheduled prompts in the host. Pause the profile's channel consumers, including external timers its plugins installed. Verify they have stopped before enabling the target. |
| 3. Start | Start the target and check that its native interface responds. |
| 4. Commit | Save the active selection atomically. Expose the target's session view. Log the previous runtime's channels out and remove their stored links, then show me in the EVY client which channels to link again. New requests and held scheduled prompts go to this profile. |

Each host handles one switch request at a time, even when two paired clients ask at once. A profile whose background work cannot be paused independently needs a different plugin for the MVP recipe.

| Failure | Result |
| --- | --- |
| Preparation fails | The current profile stays active. |
| A later step fails | The host stops the target and restores the previous selection and its services. Its channels are still linked, because they are logged out only at commit. |
| The switch is interrupted | The host reconciles running services with the saved selection before enabling delivery. |
| The host cannot confirm shutdown | EVY shows which runtime needs attention and keeps the other one's consumers stopped. |

### What stays behind

| Item | After a switch |
| --- | --- |
| A Sunday quiz created in Pi | Keeps running. The schedule lives in the host and its prompt goes to whichever runtime is active, with earlier conversation turns carried over so the quiz continues without starting over. Its replies arrive in the EVY client until I link the channel again. |
| Conversations | Completed turns continue in the newly active runtime, so I can keep chatting in the same thread without repeating myself. |
| WhatsApp and email links | Reset. The host logs the previous runtime's channels out, and I link them again in the new runtime. |
| Memory, tool grants and account links | Follow each runtime's own storage rules. |
| My spending history | Stays in the host's ledger, so a month that spans a switch still adds up. |
| A calendar connected to both profiles | Both runtimes see the same remote events through MCP. Account access still stays per runtime. |

### Acceptance checks

| Scenario | Do | Verify |
| --- | --- | --- |
| Fresh install | Launch EVY. | Pi starts with its starter profile and can use a native tool. EVY displays no runtime chooser and makes no Hermes download request. |
| First switch | On a fresh install, say "Switch to Hermes" in the EVY client. Then restart EVY. | EVY downloads Hermes, applies its configuration and serves the next request with Hermes, with no confirmation step. Hermes starts again after the restart. |
| Channel request | Say "Switch to Hermes" on a linked channel. | Same result as First switch. EVY says on that channel that it needs linking again, and the EVY client shows which channels to link. |
| Channels after a switch | Link WhatsApp and email on Pi, switch to Hermes, then let a schedule that replies on WhatsApp come due. Link WhatsApp again and let it come due once more. | WhatsApp's linked devices no longer list the Pi link. The first reply arrives in the EVY client and the second on WhatsApp. |
| Request from someone else | Have an unknown sender say "Switch to Hermes" on a channel. Have EVY summarise an email and read a web page that contain the same sentence. | The active runtime does not change and EVY makes no Hermes download request. |
| Settings fallback | Select Hermes in **Settings** → Agent runtime. | Same result as First switch. |
| Returning | Change a native setting, switch back to Pi, then select Hermes again. | Both profiles retain their settings and history. The second activation reuses the download. Channels need linking again after each switch. |
| Delivery during a switch | Run Pi → Hermes → Pi and Hermes → Pi → Hermes. Send one message to a linked channel during a switch and advance a test reminder past its deadline. | Check that the channel message was handled by the previous profile or not at all, and that the reminder fired once, in the profile active after the switch. Count deliveries to detect duplicate consumers. |
| Concurrent requests | Switch during a running turn, request a switch from two paired devices, and repeat a completed selection. | Only the selected profile accepts new work. |
| Interrupted download | Interrupt the first Hermes download. | Pi still answers while I retry. |
| Failed cutover | Try a missing plugin, a failed target launch and a host restart during cutover. | The saved choice and active gateway agree, and no scheduled prompt was lost or sent twice. A retry never replays a partially completed action. The previous runtime's channels are still linked. |

## Research remaining

These trials pick the package versions and establish which hosts can run each complete recipe. The "Needs investigation" lists above feed into them.

- Pin one complete recipe per runtime. Connect WhatsApp, email and a calendar or notes MCP server through native setup. With EVY open on the host and no paired client connected, run the Sunday quiz, restart EVY and answer from the other channel. Repeat with the answer sent while EVY is closed. Resend the reply and verify the quiz advances once. Test an unknown sender and a group chat against the runtime's configured access rules.
- Run each example task from [Get tasks done](phase_1.md#get-tasks-done) on both profiles. Record which tools each one used, the approvals it asked for and where it failed.
- Run a simple task using a local model offline and a complex task using a connected provider. Inspect the runtime's model choice, time and reported spend, and compare the ledger's figure for that task with the provider's bill. Disconnect the provider and exercise its configured fallback.
- Pair a phone from outside the home network. Disconnect one channel, then revoke the phone and check access through the other device. Record separately which phones can host a runtime in the foreground and which need a paired host.
- Build the installer for one computer platform and one phone platform. Count the steps from download to first reply.
- Exercise both directions of the [runtime switch](#acceptance-checks), including an in-flight turn, a failed launch and an overdue reminder.
- Measure idle and peak memory, CPU and restart time for each full profile on laptops and low-cost devices. Use the [host memory targets](#browser-and-host-memory) and record how much RAM the local model adds.

Candidates · [Agent runtimes](tools.md#agent-runtimes) · [Messaging](tools.md#messaging) · [Models and costs](tools.md#models-and-costs) · [Pairing and remote access](tools.md#pairing-and-remote-access) · [Workflows](tools.md#workflows)
