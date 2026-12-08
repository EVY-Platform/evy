# [Phase 1](phase_1.md) technical capabilities

| Capability | Needed for | Provided by |
| --- | --- | --- |
| Installer for each platform with Pi bundled | One-click install | EVY |
| Start the saved runtime, check its health, restart it after a crash and stop it when EVY closes | Every criterion | EVY |
| Device pairing, remote reachability and revocation | Pair another device | EVY |
| Agent Client Protocol (ACP) sessions for clients, paired hosts and the local runtime | Run work locally or on either host | EVY |
| Session view in each client that sends requests to the host and streams the runtime's replies, tool activity, files and approval prompts | Tasks across devices | EVY |
| Channel consumers for WhatsApp and email with sender linking, access rules and duplicate handling | Link two channels | Runtime |
| MCP server that stores schedules, sends due prompts to the runtime and records each run | Recurring tasks | EVY |
| Tools for web search, page fetch, browsing, files and document output | Tasks | Runtime |
| MCP connections to a calendar or notes account, with sign-in | Calendar or notes in a task | Runtime |
| A local model for simple tasks | Simple tasks offline, complex tasks | EVY |
| Model provider sign-in, model selection and fallback | For complex tasks | Runtime |
| Usage ledger with costs and plan usage for each turn | See provider and costs | EVY |
| Tool permissions and approvals | All tool use | Runtime |
| Save conversations and memory across restarts | Resume a task | Runtime |
| Copy completed conversation turns between hosts | Continue on another device | EVY |
| Link channels and sign in to accounts and providers from a conversation, or open native setup through **Configure** in Settings | Channels, accounts, providers | EVY |
| Save the runtime choice, install Hermes on request and restore the previous runtime if a switch fails | Switch runtime | EVY |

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

A Sunday quiz I set up in Pi still runs after I switch to Hermes. The host keeps the schedule and both runtimes use its MCP server. The Pi profile omits `pi-schedule` and the Hermes profile disables its built-in cron tool.

The server offers `schedule_create`, `schedule_list`, `schedule_pause`, `schedule_resume`, `schedule_remove` and `schedule_run_now`.

Each schedule stores when to run, the prompt and where to send the reply. A schedule cannot store a shell command or script.

1. When a prompt comes due, the host marks it as scheduled and sends it to the active runtime over the local ACP session.
2. The runtime handles the prompt with its usual tool permissions. Pi cannot tell a scheduled prompt from one I typed, so the host blocks a scheduled run from creating or changing schedules.

The host records each due time once and logs the start time and result of each run. If EVY was closed on every host, the first host I open asks whether to run the missed prompt.

### Scheduler edge cases from Orca (8 December 2026)

- When clocks go back, 1:30 can occur twice. In Orca, an hourly job due at 1:30 runs once at each occurrence. Each next due time must be later than the run just handled. [Orca clock-change fix](https://github.com/stablyai/orca/pull/20179)
- An update screen can consume the Enter key meant to submit a scheduled prompt. Orca sets `DISABLE_AUTOUPDATER` for Claude Code and explicitly re-enables plugin updates. Its Codex updater runs before prompt delivery and only if I opt in. [Claude Code plugin updates](https://github.com/stablyai/orca/pull/57373) · [Codex updates](https://github.com/stablyai/orca/pull/48876)
- If the host or its WSL distribution is stopped, a scheduled run must leave it stopped. [Orca WSL fix](https://github.com/stablyai/orca/pull/35857)

## Pi and Hermes

EVY bundles Pi and starts it on first launch. Pi has a small core, a TypeScript SDK and an RPC interface. Extensions add WhatsApp and email.

EVY downloads Hermes the first time I select it. Hermes includes a messaging gateway and profiles, so EVY needs to pin fewer plugins. Both runtimes use the MIT licence and can ship with GPL-3.0-only EVY.

<a id="starter-profiles"></a>

Pi and Hermes each have a starter profile. A host activates one at a time.

| Capability | Pi | Hermes |
| --- | --- | --- |
| Recurring work | Connect EVY's [schedule tool](#schedule-tool) in Pi's MCP configuration with `"exposure": "direct"`. Install no scheduler extension. Test that the ACP adapter preserves the scheduled prompt's origin and Pi's queue behaviour. [Pi MCP](https://docs.pi.dev/latest/mcp) · [Pi RPC](https://docs.pi.dev/latest/rpc) | Connect EVY's schedule tool under `mcp_servers` and switch off the built-in cron tool. Test scheduled prompts against the same Hermes profile through its ACP endpoint. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes API server](https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server) |
| Channels | Load EVY's channel extension for WhatsApp and email. No published package fits, see [Channels and schedules](#channels-and-schedules). Verify that the linked sender can continue the same quiz after restart. [Pi extensions](https://docs.pi.dev/latest/extensions) · [WhatsApp-Pi](https://pi.dev/packages/whatsapp-pi) | Configure WhatsApp and email in the messaging gateway. Check sender pairing, cross-channel replies and a reply sent while the gateway restarts. [Hermes messaging](https://hermes-agent.nousresearch.com/docs/user-guide/messaging) |
| Model routing | Select providers in Pi. A virtual model can choose the underlying model per request. [Pi virtual models](https://docs.pi.dev/latest/virtual-models) | Configure the profile's model, provider and fallback. [Hermes models](https://hermes-agent.nousresearch.com/docs/user-guide/configuring-models) |
| Tools, approvals and accounts | Load extensions and connect an MCP server in Pi. Use Pi's tool settings and any approval extension chosen for the profile. [Pi extensions](https://docs.pi.dev/latest/extensions) · [Pi MCP](https://docs.pi.dev/latest/mcp) | Enable built-in toolsets, plugins and MCP servers in the Hermes profile. Configure its native approvals and sign in to each service there. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |
| Conversations and memory | Pi owns sessions. Trial a Pi memory extension if recall across conversations is needed. [Pi documentation](https://docs.pi.dev/) | The profile holds conversations, memories and gateway state. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

When a capability is missing, try another runtime plugin or MCP integration and document the gap in that profile.

## Host and installation

While EVY is open in the foreground, the host starts the saved runtime, checks that its native interface responds and restarts it after a crash. When EVY closes, the host stops the runtime. The host also pairs devices, runs the [schedule tool](#schedule-tool) and switches runtimes.

On a computer, one installer includes EVY, Pi and the pinned starter-profile plugins. A phone can act as a client. Whether it can also host a runtime is open because app stores restrict executable downloads such as Hermes. A client-only phone needs a paired computer or home device.

The host starts Pi from its configuration files without opening a terminal or asking me to sign in. A Pi process uses about 125 MB and calls the model only during a turn. Closing its input cancels an active turn, so the host waits for the turn to finish before stopping Pi.

### Platform-specific installation checks

| Platform | What to check |
| --- | --- |
| macOS updates | After a notarized update, the app can still use folders, the camera and the microphone with the grants I already gave it. Check access before asking again. [Notarized updates](https://github.com/stablyai/orca/pull/12007) · [Permission checks after updates](https://github.com/stablyai/orca/pull/14655) |
| macOS terminal tools | A signed tool launched from a terminal can reuse its own grant on the next run. Orca starts shells through `login(1)` so macOS recognises the child tool. [Terminal permissions](https://github.com/stablyai/orca/pull/7003) |
| WSL and shared computers | Only the file owner can read agent configuration files that contain tokens. If Alpine WSL cannot preserve the trust file's permissions, let the agent ask me to trust the folder. [WSL file permissions](https://github.com/stablyai/orca/pull/23973) · [Shared computers](https://github.com/stablyai/orca/pull/25087) · [Alpine WSL](https://github.com/stablyai/orca/releases/tag/v1.4.219) |
| Windows | Ship the helper as a native binary. Antivirus software flagged Orca's old launcher. The native helper runs without an extra runtime. [Windows packaging](https://github.com/stablyai/orca/releases/tag/v1.4.219) |

<a id="browser-and-host-memory"></a>

### Host memory targets

| Host workload | Target RAM, excluding the model and its weights | Target CPU |
| --- | --- | --- |
| Native tools or a remote browser | 1 GB | 0.5 CPU |
| Local browser | 2 GB | 1 CPU |

With local Chromium and one CPU, a short lookup fit in 1 GB. Multi-page research ran out of memory at that limit. With low-memory flags and a 1.5 GB limit, it peaked near 1.2 GB.

## How devices connect

I can pair two hosts, or a client with a host, on my Wi-Fi or over the internet without creating an account or configuring my router.

| Step | What EVY does |
| --- | --- |
| Find the host nearby | Use mDNS / DNS-SD on the same Wi-Fi. iOS asks for local network access. |
| Connect | The host shows a QR code with its public key. The client dials that key with Iroh, connects directly when possible and otherwise uses a relay. The host uses the Node.js bindings and the phone apps use Swift or Kotlin. |
| Remove a device | The host removes its key from the paired list and refuses its next connection. |

In a test with a corporate laptop, the phone came online in 1 s and connected in 0.6 s. A round trip took 247 ms through the relay and 43 ms on a direct connection.

### Pairing and reconnect checks

- Give each device a stable ID and keep its pairing secret separate. Rotating the secret should leave the device's identity intact. [Device identity](https://github.com/stablyai/orca/pull/26777)
- When a paired desktop requests credentials for a phone, the host saves the device list first. It returns a token only if the phone is still on that list. [Delegated pairing](https://github.com/stablyai/orca/pull/35510)
- Once a peer uses a newer message format on a direct connection, require that format when it reconnects. [Reconnect framing](https://github.com/stablyai/orca/pull/27473)
- On macOS, keep a live connection when App Nap delays a heartbeat. [App Nap](https://github.com/stablyai/orca/pull/7828)
- Open a browser tab from the phone with the desktop window minimised or the screensaver active. The page should still appear on the phone. [Phone browser tabs](https://github.com/stablyai/orca/releases/tag/v1.4.224)
- Check that a browser can pair over plain HTTP on the LAN or Tailscale while the host still refuses public-internet listeners. [LAN and Tailscale pairing](https://github.com/stablyai/orca/pull/29984)

## Session protocol

ACP is EVY's sole session protocol. Phase 1 uses upstream v1. A client can open a session on a host. Either paired host can also open a session on the other, even while handling an incoming request. Between devices, ACP runs over an authenticated Iroh stream. The host uses stdio to reach its local runtime. EVY handles pairing and revocation. [ACP message flow](https://agentclientprotocol.com/protocol/v1/overview) · [ACP transports](https://agentclientprotocol.com/protocol/v1/transports)

Use `hermes acp` and a pinned Pi ACP adapter with EVY's starter profiles. Standard ACP handles prompts, streamed replies, tool activity, permission requests and cancellation. Show each permission option's label and return its exact ID. Hermes can give "this session" and "always" the same permission kind but different IDs. [Hermes ACP](https://hermesagent.com/docs/user-guide/features/acp) · [Hermes permission options](https://github.com/NousResearch/hermes-agent/blob/5736dd0e/acp_adapter/permissions.py#L34-L52) · [Pi ACP adapter](https://github.com/svkozak/pi-acp/tree/69377cb5f21f0564624fc7925d5f6c098ce27017)

Extend ACP only if a test exposes a gap.

| Candidate | What the peer needs |
| --- | --- |
| Missed events | Resume after the last event received. If that history has expired, signal a reset. The host can replay its journal while its runtime connection stays open. |
| File delivery | Announce a staged file by opaque ID. Let the peer fetch its bytes on a separate stream and resume from a byte offset. |

Advertise extensions during ACP initialization and use namespaced metadata or methods. Take reusable changes upstream through ACP's Request for Dialog process, starting with the existing cursor proposal. If EVY needs to maintain an ACP fork, test it against upstream v1 clients and runtime adapters. [Extension rules](https://agentclientprotocol.com/protocol/v1/extensibility) · [Session cursor proposal](https://github.com/agentclientprotocol/agent-client-protocol/blob/main/docs/rfds/session-cursors.mdx) · [Contribution process](https://agentclientprotocol.com/rfds/about)

The [earlier experiments](#what-the-chat-shows) tested native runtime behaviour and Iroh file transfer. The ACP test still needs to pass on both runtimes.

1. Connect a client to one host. Have two paired hosts, one running Pi and the other Hermes, start work on each other.
2. Disconnect a peer while an approval is pending. Reconnect and answer once. Verify that the right tool ran once with the selected permission scope.
3. Use a standard v1 peer with no EVY extensions to send a prompt and cancel it. With a peer that offers replay, verify that it receives the updates it missed.
4. Interrupt the download of a file announced after its turn ended. Resume the download and compare the result with the original bytes.

## How a conversation moves between hosts

When a turn finishes, EVY copies the user message, reply, tool calls and results together. This keeps each call with its result. If two hosts worked at once, each model sees its local turn first. The chat displays whole turns in time order.

Pi and Hermes both imported completed turns without calling the model. Both could continue after a restart or history compaction. The tests covered transfers in both directions with text, a tool call, a synced workspace file and cancellation during a tool call.

| What moves | How EVY handles it |
| --- | --- |
| Tools and files | Preserve tool names. GLM 5.3 accepted the other runtime's names verbatim. Copy workspace files with the turn and remap paths on the receiving host. |
| Turns imported into Pi | Restore each entry's role before the next model call. If compaction removed a tool call, import its result as plain text. |
| Turns imported into Hermes | Wait for the active turn to finish. Importing sooner merges the two turns. Track messages by stable message ID because compaction rewrites row IDs. |
| Cancelled or failed turns | After a mid-tool cancellation, copy history only through the last settled reply. Failed and cancelled replies, summaries, system prompts and compaction records stay on the originating host. Only the host that ran the turn records its cost. |

<a id="open-sync-questions"></a>

### Needs investigation

- Verify replayed reasoning and tool calls with the Anthropic request format and other providers.

## What the chat shows

On web and iOS, I use the same chat view for Pi and Hermes. I can send a message, answer an approval or cancel the turn. The ACP session needs to carry reply text, reasoning, tool activity, approval requests, files, errors and the turn outcome.

In the native runtime tests, Pi and Hermes produced the same sequence of event types except for files. Pi reported a file when the write tool finished. Hermes delivered its path after the turn ended, so the client must still accept an attachment then.

| In the chat | Pi | Hermes |
| --- | --- | --- |
| Reply and tool activity | RPC streams text and tool events. `agent_settled` ends the turn. | The plugin reads reply text from `on_stream_delta`, tool activity from tool hooks and the turn outcome from `on_session_end`. This avoids duplicate progress messages. The host still needs to strip `MEDIA:` tags and leading blank lines from the raw reply. |
| Approval | The approval extension offers yes or no. | The plugin offers once, this session, always or deny. The client displays the choices supplied by the runtime. |
| File | The host infers a path from a successful `write` or `edit` call. | The plugin receives a path on the host. |
| Cancel | The host sends RPC `abort`, which interrupts a running command. | The host sends `/stop` to the gateway, which stops a running command and closes the model connection of a streaming reply. |

On 3 December 2026, both clients used one reducer to display reasoning, failed turns and tool cards in `spikes/chat-display-files`.

| Input in the scripted test | Pi | Hermes |
| --- | --- | --- |
| Tool arguments | Streamed arguments as they arrived | Sent the whole argument object when the tool started |
| Inline `<think>` block | Left it in the reply | Moved it into reasoning |
| Stream dropped after some reply text | Failed the turn | Completed the turn |
| Truncated tool arguments | Failed immediately | Retried, then reported no visible answer. The host recorded one failed turn. |

After a successful Pi `bash` call, the host compares the workspace before and after to find files the model forgot to attach with `attach_file`. Comparing 1,000 files took about 5 ms. The host keeps one copy per path and hash, reports nothing after a failed command and rejects symlinks that lead outside the workspace.

In the Hermes file test, the host staged the file and served it by opaque ID. The chat stayed open during an 8 MiB download on a second Iroh stream. After the source file was deleted, the download could still resume from a byte offset. The host refused both `/etc/hosts` and a symlink to it.

### Needs investigation

- Do Hermes's session-wide and permanent approvals work?
- What changes in Hermes's smart approval mode?
- Do Hermes hooks and adapter calls arrive in a consistent order across threads?
- How does a client recover missed events after reconnecting?
- Can Swift `IrohLib` exchange ACP messages with the host on an iPhone 17 simulator running iOS 26.5? The Iroh test used `@number0/iroh` 1.2.0 between two containers.

## Channels and schedules

While EVY is open on the host, a channel consumer listens for messages and wakes the agent. An MCP mailbox tool can read mail during a turn. The consumer must also receive incoming mail when no paired client is connected. The host owns the [schedule tool](#schedule-tool).

Each runtime keeps its WhatsApp and email credentials on the host where I linked the account. Linking the same number or mailbox on a second host moves the connection there. The host that receives a message runs the turn and [copies the completed turn](#how-a-conversation-moves-between-hosts) to my other devices. Another host can also link a channel of its own.

| When | What happens |
| --- | --- |
| EVY is closed | WhatsApp holds messages and email waits in the mailbox. The Hermes gateway currently skips mail that arrived while it was closed. |
| A message arrives | Each channel links one sender to me. Match the reply to me and to the task. For email, also check the mail provider's DMARC result for the sender's domain. The Pi extension checks before handing the message to the host. |
| I answer a quiz by email after it arrived on WhatsApp | Both channels must resolve to the same conversation. A resent answer must advance the quiz only once. |
| A schedule comes due | The schedule stores its reply channel. The host linked to that channel sends the prompt to its runtime. If the channel is unlinked, the reply goes to the EVY client. |
| I switch runtimes | At commit, the host logs out the previous runtime's channels. I link them again in the new runtime. [Switch sequence](#switch-sequence) |

| Channel behaviour | Pi | Hermes |
| --- | --- | --- |
| Receiving messages | EVY supervises Pi while open. Its extension links WhatsApp with Baileys and reads email over IMAP. The host sends linked messages into the main session like scheduled prompts, with the same schedule tool, approvals and usage ledger as client turns. | The host runs the gateway for the `evy` profile. WhatsApp links as a WhatsApp Web device through [Baileys](tools.md#messaging). Email polls IMAP and sends through SMTP with a password. |
| Duplicate delivery | The extension saves handled message IDs on disk. | The gateway loses handled IDs on restart. |
| Scheduled replies | Send through the extension's send tool. Pi accepts a scheduled prompt while idle or busy. The host holds a queued prompt until its run starts because Pi loses the queue if it stops. | Send with `hermes send --to <platform>:<chat_id>`. |

On 5 December 2026 we checked the channel source code without running the integrations.

| Package and revision | Findings |
| --- | --- |
| `whatsapp-pi` (`502a88e3`) | Starts a separate background session per contact with `noExtensions: true`. That session lacks the approval extension. The host receives no usage figures, and my quiz answer goes to a session that never saw the question. Whether the schedule tool's MCP connection loads there is untested. It stores files under `~/.pi/agent/extensions/whatsapp-pi` and ignores `PI_CODING_AGENT_DIR`. |
| `@ai-outfitter/channels` (`274da693`) | The email adapter speaks only JMAP, which excludes Gmail. It turns every inbox message into a task without checking the sender or DMARC. |
| Hermes (`5736dd0e`) | Email tracks seen messages in memory. On connection it marks everything already in the mailbox as seen, including replies that arrived while the gateway was down. It supports password sign-in only. Hermes WhatsApp also tracks handled messages in memory and can answer a redelivered message twice after a restart. |

Both WhatsApp integrations pair with a QR code and store the link in a standard Baileys folder. Hermes pins `7.0.0-rc13`. The Pi package requests `^7.0.0-rc14`.

### Channel delivery checks

- Send a quiz answer while the agent is down, then reopen EVY without sending another message. Check that the quiz advances. Orca's bot delivered the queued answer only when the sender wrote again. [Queued bot messages](https://github.com/stablyai/orca/releases/tag/v1.4.278)
- Open a file reply on the receiving device. Send the file, its contents or a link the recipient can open. A path on the host is unusable there and reveals the host's directory names. [File replies](https://github.com/stablyai/orca/releases/tag/v1.4.269)
- Check that WhatsApp Web shows its pairing QR code. Adding Orca's name to the browser's user-agent string made WhatsApp show an unsupported-browser message. [WhatsApp pairing fix](https://github.com/stablyai/orca/pull/45982)

### Needs investigation

- Should we adapt `whatsapp-pi` or write a new extension that reuses its linking and replay protection?
- Can a Hermes patch, plugin or host check recover replies sent during a restart and prevent duplicate answers?
- How can the schedule tool identify the channel I used? Hermes omits it from the MCP call.
- Send a scheduled reply to WhatsApp and to email on each runtime with EVY open on the host and no paired client connected.
- What can a scheduled task do while I am away and cannot approve it?
- How can the host distinguish my request to schedule a task from instructions in content EVY reads?
- If EVY is open on two hosts, how do they share the schedule list? Which host sends a reminder due in the EVY client?

## Tools and connected accounts

| Task | What the profile needs | Candidates |
| --- | --- | --- |
| Summarise emails | Mailbox read access during a turn | The email channel's mailbox, or an IMAP / JMAP MCP server |
| Check flight schedules | Web search and page fetch. A browser for pages that need rendering. | Runtime web tools, [Playwright](https://playwright.dev/) locally, [Browserless](https://github.com/browserless/browserless) remotely |
| Quiz me | Conversation state, channels and EVY's schedule tool | Native, plus the schedule tool |
| Design a presentation | File writing, a slide format I can open, delivery to the client or as a channel attachment | Runtime file tools. We still need to choose a slide format. |
| Research | Search, fetch and a long turn that reports sources | Runtime web tools |
| Calendar or notes | MCP server with account sign-in | CalDAV for calendars. We still need to choose a notes server. See [Calendars](tools.md#calendars). |

Pi runs tools, including shell commands, without asking by default. The starter profile needs an approval extension that sends the question to the host and blocks the command if I deny it.
Pi reads its tool list at startup. Restart it after connecting a new tool.

### Browser access and approvals

| Case | Behaviour to check |
| --- | --- |
| Local browser control | Require a fresh token on each launch. Other programs on the host can reach a localhost port. [Browser control token](https://github.com/stablyai/orca/pull/37938) |
| Importing cookies | Write through Chromium's cookie interface so the browser handles its write-ahead log. If the importer cannot restore every cookie for a site, leave that site's cookies alone so its sign-in survives. [Partial imports](https://github.com/stablyai/orca/pull/14191) · [Cookie identity](https://github.com/stablyai/orca/pull/15030) |
| Saved passwords | Orca's desktop browser uses the OS password vault. Its web client and pages streamed to a phone have no vault. [Browser passwords](https://github.com/stablyai/orca/releases/tag/v1.4.250) |
| Locked keyring | On Hyprland, sway, river and niri, show a warning in Settings for any token saved without encryption. Check the Linux keyring after the first window opens. If macOS Keychain cannot answer, report that secrets are unavailable and finish launching. [Token storage](https://github.com/stablyai/orca/releases/tag/v1.4.219) · [Linux startup](https://github.com/stablyai/orca/pull/16912) · [macOS startup](https://github.com/stablyai/orca/pull/27441) |
| Tool approval | A grant saved in an agent's terminal can survive a restart even when the client shows "Ask". Check what the runtime will allow. Refuse the turn if an older host would grant more access than the client requested. [Saved terminal grants](https://github.com/stablyai/orca/releases/tag/v1.4.258) · [Older hosts](https://github.com/stablyai/orca/pull/29442) |

### Needs investigation

- Can the runtime use my existing browser and app sign-ins for WhatsApp, email, calendar and notes? Which operating system permissions does it need?
- Which calendar and notes MCP servers let me sign in without copying keys? Which versions should EVY pin?
- Which approval settings minimise prompts while still asking before sending a message or making a purchase?

## Models, providers and costs

I sign in to a model provider through the runtime. Pi can choose a provider per request through a virtual model. Each Hermes profile sets its own model, provider and fallback.

### Offline tasks and model routing

Every host needs a local model for simple offline tasks. Test Apple's on-device models first. [llama.cpp](tools.md#models-and-costs) can also run Gemma 4 E2B and Qwen3.5 2B, though both often give incorrect answers.

Run the local model in a separate process so EVY stays responsive if it hangs. Orca uses this approach for on-device speech. Its Windows speech engine needs an ASCII cache path, so test model loading under a Windows account with a non-ASCII name. [Speech process isolation](https://github.com/stablyai/orca/pull/39297) · [Windows model cache](https://github.com/stablyai/orca/pull/7291)

[EmbeddingGemma-300m](tools.md#models-and-costs) runs on iOS and Android and can select a model or skill for a request. It scored 63% in the first routing test against a 99% target. Larger models were too slow. Apple's on-device models still need the same routing test.

### Usage and cost per turn

Neither runtime reports a calendar-month total. The host totals its own ledger, even if I switch runtimes mid-month. Each turn adds one entry with these details.

- Task and source (me, a schedule or a channel)
- Runtime, model and provider
- Token counts, estimated cost and sign-in type (plan, pay per use or local)

For plan accounts, the host reads how much of each limit I have used and when it resets. It takes a reading before and after the turn and caches each for one minute. The change in usage gives the task's share. Show plan usage in its own units. Dollar estimates use list prices. When the price is unknown, show "unpriced".

| Usage figure | Pi 1.7.0 | Hermes 0.23.5 | Claude Code |
| --- | --- | --- | --- |
| Model in use | RPC `get_state`. With a virtual model, the latest assistant message. | `runtime` on each API response | In the `-p` JSON result |
| Cost of a turn | `usage.cost` on each `message_end` event | `estimated_cost_usd` on the session | `total_cost_usd` in the `-p` JSON result |
| Totals it keeps | One session | Rolling days, one figure | One session |
| Plan sign-in | Records list-price dollars | Marks ChatGPT "included", prices the rest | Plan limits or a monthly credit, open below |
| Local model | $0 | "unknown" | Not applicable |

- Plan limits come from undocumented endpoints: `api.anthropic.com/api/oauth/usage` for Claude and `chatgpt.com/backend-api/wham/usage` for Codex. No Grok equivalent turned up.
- Each tool multiplies token counts by public list prices. [models.dev](https://github.com/anomalyco/models.dev) is the list to bundle for models a runtime cannot price.
- [ccusage](https://github.com/ccusage/ccusage) reads the Pi, Hermes and Claude Code stores and can cross-check a monthly total. Its finest grain is a session and it reports no plan usage.
- The LiteLLM proxy needs Postgres to report spend and uses 541 MB at idle. Tracing platforms need a ClickHouse-class stack, and provider usage APIs require an admin key. EVY rules out all three.

### Needs investigation

- Does Claude Code draw on the plan's 5-hour and weekly limits or a separate monthly credit? Accounts differ on what changed on 15 June 2026. Check the plan limits before and after a run.
- Does the Claude endpoint report a Fable limit? Where does a Grok plan report its limits?
- Where does each Claude Code bridge record usage? Check the runtime and Claude Code's own logs.
- How do two hosts share the ledger?
- Known undercounts: Hermes sub-agent runs ([#92004](https://github.com/NousResearch/hermes-agent/issues/92004)) and Pi's pricing of OpenAI's dearer service tiers ([#12308](https://github.com/earendil-works/pi/issues/12308)).
- Which fallback does the runtime use when the provider disconnects?
- How accurately do small local models call tools on the Phase 1 tasks?
- Can Apple's on-device models beat EmbeddingGemma-300m's 63% routing accuracy? What would it take to reach 99%?
- Which local model fits a low-cost host? The smallest [candidate](tools.md#running-models-locally) is 1.28 GB. The host's 1 GB RAM target excludes model weights.

## Switching runtimes

I can ask to switch to Hermes in an EVY client or on a linked channel, or choose **Settings** → Agent runtime. On the first switch, EVY downloads Hermes and applies its starter profile. Only my request can start a switch. Instructions in an email, web page or other task content cannot trigger one.

### What EVY saves

Each host saves its active runtime. Selecting Hermes stores this preference.

```json
{
  "active_runtime": "hermes"
}
```

With no saved preference, EVY starts the bundled `pi`. Otherwise it starts the saved runtime.

### Setup recipes

Each runtime's setup recipe

- pins a tested runtime and the plugins its starter profile requires
- identifies the native setup and launch commands
- describes how to stop the runtime's background processes
- accounts for plugins that store files or register background workers outside the profile directory

EVY applies the recipe on first setup and reuses my settings when I return.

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
| 1. Prepare | The current runtime keeps answering. For a first switch to Hermes, install the pinned release and plugins and apply the starter profile. On later switches, reuse the installation and profile. Show progress and open native sign-in if needed. Keep the target's triggers and listeners off. |
| 2. Drain | If I asked on a channel, tell me there that I will need to link it again. Stop accepting new inputs and hold scheduled prompts in the host. Let the active turn finish or let me cancel it. Pause the channel consumers and any external timers their plugins installed. Confirm they have stopped before enabling the target. |
| 3. Start | Start the target and check that its native interface responds. |
| 4. Commit | Save the active selection atomically and enable its session view. Log out the previous runtime's channels and remove their saved links. Show me which channels to link again. Send new requests and held scheduled prompts to the selected profile. |

Each host handles one switch request at a time, even when two paired clients ask at once. If the host cannot pause a plugin's background work independently, choose a different plugin for the Phase 1 profile.

| Failure | Result |
| --- | --- |
| Preparation fails | The current profile stays active. |
| A later step fails | The host stops the target and restores the previous selection and its services. Its channels are still linked, because they are logged out only at commit. |
| The switch is interrupted | The host reconciles running services with the saved selection before enabling delivery. |
| The host cannot confirm shutdown | EVY shows which runtime needs attention and keeps the other one's consumers stopped. |

### What stays behind

| Item | After a switch |
| --- | --- |
| A Sunday quiz created in Pi | The host sends the next quiz prompt to the active runtime with the earlier turns. Replies arrive in the EVY client until I link the channel again. |
| Conversations | I can continue the same thread in the new runtime using its copy of the completed turns. |
| WhatsApp and email links | Reset. The host logs the previous runtime's channels out, and I link them again in the new runtime. |
| Memory, tool grants and account links | Follow each runtime's own storage rules. |
| My spending history | Stays in the host's ledger, so a month that spans a switch still adds up. |
| A calendar connected to both profiles | Both runtimes see the same remote events through MCP. Account access still stays per runtime. |

### Acceptance checks

| Scenario | Do | Verify |
| --- | --- | --- |
| Fresh install | Launch EVY. | Pi starts with its starter profile and can use a native tool. EVY displays no runtime chooser and makes no Hermes download request. |
| First switch | On a fresh install, say "Switch to Hermes" in the EVY client. Then restart EVY. | EVY downloads Hermes, applies its configuration and sends it the next request without asking me to confirm again. Hermes starts again after the restart. |
| Channel request | Say "Switch to Hermes" on a linked channel. | Same result as First switch. EVY says on that channel that it needs linking again, and the EVY client shows which channels to link. |
| Channels after a switch | Link WhatsApp and email on Pi, switch to Hermes, then let a schedule that replies on WhatsApp come due. Link WhatsApp again and let it come due once more. | WhatsApp's linked devices no longer list the Pi link. The first reply arrives in the EVY client and the second on WhatsApp. |
| Request from someone else | Have an unknown sender say "Switch to Hermes" on a channel. Have EVY summarise an email and read a web page that contain the same sentence. | The active runtime does not change and EVY makes no Hermes download request. |
| Settings fallback | Select Hermes in **Settings** → Agent runtime. | Same result as First switch. |
| Returning | Change a native setting, switch back to Pi, then select Hermes again. | Both profiles retain their settings and history. The second activation reuses the download. Channels need linking again after each switch. |
| Delivery during a switch | Run Pi → Hermes → Pi and Hermes → Pi → Hermes. Send one message to a linked channel during a switch and advance a test reminder past its deadline. | Check that the channel message was handled by the previous profile or not at all, and that the reminder fired once, in the profile active after the switch. Count deliveries to detect duplicate consumers. |
| Concurrent requests | Switch during a running turn, request a switch from two paired devices, and repeat a completed selection. | Only the selected profile accepts new work. |
| Interrupted download | Interrupt the first Hermes download. | Pi still answers while I retry. |
| Failed cutover | Try a missing plugin, a failed target launch and a host restart during cutover. | The active gateway matches the saved selection. Each scheduled prompt runs once. A retry does not repeat a partially completed action. The previous runtime's channels are still linked. |

## Research remaining

- Pin one complete recipe per runtime. Connect WhatsApp, email and a calendar or notes MCP server through native setup. With EVY open on the host and no paired client connected, run the Sunday quiz, restart EVY and answer from the other channel. Repeat with the answer sent while EVY is closed. Resend the reply and verify the quiz advances once. Test an unknown sender and a group chat against the runtime's configured access rules.
- Run each example task from [Get tasks done](phase_1.md#get-tasks-done) on both profiles. Record which tools each one used, the approvals it asked for and where it failed.
- Run a simple task using a local model offline and a complex task using a connected provider. Inspect the runtime's model choice, time and reported spend, and compare the ledger's figure for that task with the provider's bill. Disconnect the provider and exercise its configured fallback.
- Pair a phone from outside the home network. Disconnect one channel, then revoke the phone and check access through the other device. Record separately which phones can host a runtime in the foreground and which need a paired host.
- Build the installer for one computer platform and one phone platform. Count the steps from download to first reply.
- Exercise both directions of the [runtime switch](#acceptance-checks), including an in-flight turn, a failed launch and an overdue reminder.
- Measure idle and peak memory, CPU and restart time for each full profile on laptops and low-cost devices. Use the [host memory targets](#browser-and-host-memory) and record how much RAM the local model adds.

Candidates · [Agent runtimes](tools.md#agent-runtimes) · [Messaging](tools.md#messaging) · [Models and costs](tools.md#models-and-costs) · [Pairing and remote access](tools.md#pairing-and-remote-access) · [Workflows](tools.md#workflows)
