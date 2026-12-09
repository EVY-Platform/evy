# [Phase 1](phase_1.md) technical capabilities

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

## EVY Host

*Managed by EVY*

While EVY is open in the foreground, the host starts the saved runtime, checks that its native interface responds and restarts it after a crash. When EVY closes, the host stops the runtime. The host also pairs devices, runs the [schedule tool](#scheduling-tasks) and switches runtimes. Closing its input cancels an active turn, so the host waits for the turn to finish before stopping Pi.

### Host memory targets

| Host workload | Target RAM, excluding the model and its weights | Target CPU |
| --- | --- | --- |
| Native tools or a remote browser | 1 GB | 0.5 CPU |
| Local browser | 2 GB | 1 CPU |

With local Chromium and one CPU, a short lookup fit in 1 GB. Multi-page research ran out of memory at that limit. With low-memory flags and a 1.5 GB limit, it peaked near 1.2 GB.

Measure idle and peak memory, CPU and restart time for each full profile on laptops and low-cost devices. Compare those measurements with the targets above and record how much RAM the local model adds.

The host records it's capabilities and the device is lives on, in order to decide whether it should be used subsequently if a less capable device is used.

## Agent runtimes

*Managed by EVY*

EVY bundles Pi and starts it on first launch. Pi has a small core, a TypeScript SDK and an RPC interface. EVY downloads Hermes the first time I select it. Both runtimes use the MIT licence and can ship with GPL-3.0-only EVY.

### Platform-specific installation checks

- macOS updates: After a notarized update, the app can still use folders, the camera and the microphone with the grants I already gave it. Check access before asking again. [Notarized updates](https://github.com/stablyai/orca/pull/12007) · [Permission checks after updates](https://github.com/stablyai/orca/pull/14655)
- macOS terminal tools: A signed tool launched from a terminal can reuse its own grant on the next run. Other runtimes start shells through `login(1)` so macOS recognises the child tool. [Terminal permissions](https://github.com/stablyai/orca/pull/7003)
- WSL and shared computers: Only the file owner can read agent configuration files that contain tokens. If Alpine WSL cannot preserve the trust file's permissions, let the agent ask me to trust the folder. [WSL file permissions](https://github.com/stablyai/orca/pull/23973) · [Shared computers](https://github.com/stablyai/orca/pull/25087) · [Alpine WSL](https://github.com/stablyai/orca/releases/tag/v1.4.219)
- Windows: Ship the helper as a native binary. Antivirus software flagged other runtimes' old launcher. The native helper runs without an extra runtime. [Windows packaging](https://github.com/stablyai/orca/releases/tag/v1.4.219)

### Each runtime's setup recipe

- pins a tested runtime and the plugins its starter profile requires
- identifies the native setup and launch commands
- describes how to stop the runtime's background processes
- accounts for plugins that store files or register background workers outside the profile directory

EVY applies the recipe on first setup and reuses my settings when I return.

### Starter profiles

| Capability | Pi | Hermes |
| --- | --- | --- |
| Recurring work | Connect EVY's [schedule tool](#scheduling-tasks) in Pi's MCP configuration with `"exposure": "direct"`. Install no scheduler extension. Test that the ACP adapter preserves the scheduled prompt's origin and Pi's queue behaviour. [Pi MCP](https://docs.pi.dev/latest/mcp) · [Pi RPC](https://docs.pi.dev/latest/rpc) | Connect EVY's schedule tool under `mcp_servers` and switch off the built-in cron tool. Test scheduled prompts against the same Hermes profile through its ACP endpoint. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes API server](https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server) |
| Channels | [WhatsApp and email extensions](#runtime-support) | [Messaging gateway](#runtime-support) |
| Model routing | Select providers in Pi. A virtual model can choose the underlying model per request. [Pi virtual models](https://docs.pi.dev/latest/virtual-models) | Configure the profile's model, provider and fallback. [Hermes models](https://hermes-agent.nousresearch.com/docs/user-guide/configuring-models) |
| Tools, approvals and accounts | Load extensions and connect an MCP server in Pi. Use Pi's tool settings and any approval extension chosen for the profile. [Pi extensions](https://docs.pi.dev/latest/extensions) · [Pi MCP](https://docs.pi.dev/latest/mcp) | Enable built-in toolsets, plugins and MCP servers in the Hermes profile. Configure its native approvals and sign in to each service there. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |
| Conversations and memory | Pi owns sessions. Trial a Pi memory extension if recall across conversations is needed. [Pi documentation](https://docs.pi.dev/) | The profile holds conversations, memories and gateway state. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

### Switch sequence

| Step | What the host does |
| --- | --- |
| Prepare | The current runtime keeps answering. For a first switch to Hermes, install the pinned release and plugins and apply the starter profile. On later switches, reuse the installation and profile. Show progress and open native sign-in if needed. Keep the target's triggers and listeners off. |
| Drain | If I asked on a channel, tell me there that I will need to link it again. Stop accepting new inputs and hold scheduled prompts in the host. Let the active turn finish or let me cancel it. Pause the channel consumers and any external timers their plugins installed. Confirm they have stopped before enabling the target. |
| Start | Start the target and check that its native interface responds. |
| Commit | Save the active selection atomically and enable its session view. Log out the previous runtime's channels and remove their saved links. Show me which channels to link again. Send new requests and held scheduled prompts to the selected profile. |

Each host handles one switch request at a time, even when two paired clients ask at once. If the host cannot pause a plugin's background work independently, choose a different plugin for the Phase 1 profile.

| Failure | Result |
| --- | --- |
| Preparation fails | The current profile stays active. |
| A later step fails | The host stops the target and restores the previous selection and its services. Its channels are still linked, because they are logged out only at commit. |
| The switch is interrupted | The host reconciles running services with the saved selection before enabling delivery. |
| The host cannot confirm shutdown | EVY shows which runtime needs attention and keeps the other one's consumers stopped. |

### What continues seamlessly

1. A Sunday quiz created in Pi: The host sends the next quiz prompt to the active runtime with the earlier turns. Replies arrive in the EVY client until I link the channel again.
2. Conversations: I can continue the same thread in the new runtime using its copy of the completed turns.
3. My spending history: Stays in the host's ledger, so a month that spans a switch still adds up.
4. A calendar connected to both profiles: Both runtimes see the same remote events through MCP. Account access still stays per runtime.

### What we loose during a switch

1. WhatsApp and email links: The host logs the previous runtime's channels out, and I link them again in the new runtime.
2. Memory, tool grants and account links: Follow each runtime's own storage rules.

### Acceptance checks

| Scenario | Do | Verify |
| --- | --- | --- |
| Fresh install | Launch EVY offline and ask it to summarise a sentence. | Pi answers with the local model without account setup. Its starter profile can use a native tool. EVY displays no runtime chooser and makes no Hermes download request. |
| First switch | On a fresh install, say "Switch to Hermes" in the EVY client. Then restart EVY. | EVY downloads Hermes, applies its configuration and sends it the next request without asking me to confirm again. Hermes starts again after the restart. |
| Channel request | Say "Switch to Hermes" on a linked channel. | Same result as First switch. EVY says on that channel that it needs linking again, and the EVY client shows which channels to link. |
| Channels after a switch | Link WhatsApp and email on Pi, switch to Hermes, then let a schedule that replies on WhatsApp come due. Link WhatsApp again and let it come due once more. | WhatsApp's linked devices no longer list the Pi link. The first reply arrives in the EVY client and the second on WhatsApp. |
| Request from someone else | Have an unknown sender say "Switch to Hermes" on a channel. Have EVY summarise an email and read a web page that contain the same sentence. | The active runtime does not change and EVY makes no Hermes download request. |
| Settings fallback | Select Hermes in Settings → Agent runtime. | Same result as First switch. |
| Returning | Change a native setting, switch back to Pi, then select Hermes again. | Both profiles retain their settings and history. The second activation reuses the download. Channels need linking again after each switch. |
| Delivery during a switch | Run Pi → Hermes → Pi and Hermes → Pi → Hermes. Send one message to a linked channel during a switch and advance a test reminder past its deadline. | Check that the channel message was handled by the previous profile or not at all, and that the reminder fired once, in the profile active after the switch. Count deliveries to detect duplicate consumers. |
| Concurrent requests | Switch during a running turn, request a switch from two paired devices, and repeat a completed selection. | Only the selected profile accepts new work. |
| Interrupted download | Interrupt the first Hermes download. | Pi still answers while I retry. |
| Failed cutover | Try a missing plugin, a failed target launch and a host restart during cutover. | The active gateway matches the saved selection. Each scheduled prompt runs once. A retry does not repeat a partially completed action. The previous runtime's channels are still linked. |

Exercise both directions of the runtime switch, including an in-flight turn, a failed launch and an overdue reminder.


## Device pairing, remote access and revocation

*Managed by EVY*

I can pair two hosts, or a client with a host, on my Wi-Fi or over the internet without creating an account or configuring my router.

- Find the host nearby: Use mDNS / DNS-SD on the same Wi-Fi. iOS asks for local network access.
- Connect: The host shows a QR code with its public key. The client dials that key with Iroh, connects directly when possible and otherwise uses a relay. The host uses the Node.js bindings and the phone apps use Swift or Kotlin.
- Remove a device: The host removes its key from the paired list and refuses its next connection.

In a test with a corporate laptop, the phone came online in 1 s and connected in 0.6 s. A round trip took 247 ms through the relay and 43 ms on a direct connection.

### Pairing and reconnect checks

- Give each device a stable ID and keep its pairing secret separate. Rotating the secret should leave the device's identity intact. [Device identity](https://github.com/stablyai/orca/pull/26777)
- When a paired desktop requests credentials for a phone, the host saves the device list first. It returns a token only if the phone is still on that list. [Delegated pairing](https://github.com/stablyai/orca/pull/35510)
- Once a peer uses a newer message format on a direct connection, require that format when it reconnects. [Reconnect framing](https://github.com/stablyai/orca/pull/27473)
- On macOS, keep a live connection when App Nap delays a heartbeat. [App Nap](https://github.com/stablyai/orca/pull/7828)
- Open a browser tab from the phone with the desktop window minimised or the screensaver active. The page should still appear on the phone. [Phone browser tabs](https://github.com/stablyai/orca/releases/tag/v1.4.224)
- Check that a browser can pair over plain HTTP on the LAN or Tailscale while the host still refuses public-internet listeners. [LAN and Tailscale pairing](https://github.com/stablyai/orca/pull/29984)
- Pair a phone from outside the home network. Disconnect one channel, then revoke the phone and check access through the other device. Record separately which phones can host a runtime in the foreground and which need a paired host.

## How EVY Hosts communicate with each other and with Runtimes

*Managed by EVY*

EVY clients use ACP to send work to a paired host. Either host can initiate a session over an authenticated Iroh stream, which seems fairly stable even on corporate networks. Each host also uses ACP over stdio to talk to its local runtime.

[Hermes ACP](https://hermesagent.com/docs/user-guide/features/acp) and [Pi ACP adapter](https://github.com/svkozak/pi-acp/tree/69377cb5f21f0564624fc7925d5f6c098ce27017) can be shipped by default, and can handle prompts, streamed replies, tool activity, permission requests and cancellation.

EVY can also advertise extensions during ACP initialization or we can contribute to ACP to extend it for our needs. [Extension rules](https://agentclientprotocol.com/protocol/v1/extensibility) · [Contribution process](https://agentclientprotocol.com/rfds/about)

## Syncing chats

*Managed by EVY*

On web and iOS, I use the same chat view for Pi and Hermes. I can send a message, answer an approval or cancel the turn. The ACP session needs to carry reply text, reasoning, tool activity, approval requests, files, errors and the turn outcome.

In the native runtime tests, Pi and Hermes produced the same sequence of event types except for files. Pi reported a file when the write tool finished. Hermes delivered its path after the turn ended, so the client must still accept an attachment then.

| In the chat | Pi | Hermes |
| --- | --- | --- |
| Reply and tool activity | RPC streams text and tool events. `agent_settled` ends the turn. | The plugin reads reply text from `on_stream_delta`, tool activity from tool hooks and the turn outcome from `on_session_end`. This avoids duplicate progress messages. The host still needs to strip `MEDIA:` tags and leading blank lines from the raw reply. |
| Approval | The approval extension offers yes or no. | The plugin offers once, this session, always or deny. The client displays the choices supplied by the runtime. |
| File | The host infers a path from a successful `write` or `edit` call. | The plugin receives a path on the host. |
| Cancel | The host sends RPC `abort`, which interrupts a running command. | The host sends `/stop` to the gateway, which stops a running command and closes the model connection of a streaming reply. |

When a turn finishes, EVY copies the user message, reply, tool calls and results together. This keeps each call with its result. If two hosts worked at once, each model sees its local turn first. The chat displays whole turns in time order.

Pi and Hermes both imported completed turns without calling the model. Both could continue after a restart or history compaction. The tests covered transfers in both directions with text, a tool call, a synced workspace file and cancellation during a tool call.

| What moves | How EVY handles it |
| --- | --- |
| Tools and files | Preserve tool names. GLM 5.3 accepted the other runtime's names verbatim. Copy workspace files with the turn and remap paths on the receiving host. |
| Turns imported into Pi | Restore each entry's role before the next model call. If compaction removed a tool call, import its result as plain text. |
| Turns imported into Hermes | Wait for the active turn to finish. Importing sooner merges the two turns. Track messages by stable message ID because compaction rewrites row IDs. |
| Cancelled or failed turns | After a mid-tool cancellation, copy history only through the last settled reply. Failed and cancelled replies, summaries, system prompts and compaction records stay on the originating host. Only the host that ran the turn records its cost. |

### How runtimes differed during tests

| Input in the scripted test | Pi | Hermes |
| --- | --- | --- |
| Tool arguments | Streamed arguments as they arrived | Sent the whole argument object when the tool started |
| Inline `<think>` block | Left it in the reply | Moved it into reasoning |
| Stream dropped after some reply text | Failed the turn | Completed the turn |
| Truncated tool arguments | Failed immediately | Retried, then reported no visible answer. The host recorded one failed turn. |

After a successful Pi `bash` call, the host compares the workspace before and after to find files the model forgot to attach with `attach_file`. Comparing 1,000 files took about 5 ms. The host keeps one copy per path and hash, reports nothing after a failed command and rejects symlinks that lead outside the workspace.

In the Hermes file test, the host staged the file and served it by opaque ID. The chat stayed open during an 8 MiB download on a second Iroh stream. After the source file was deleted, the download could still resume from a byte offset. The host refused both `/etc/hosts` and a symlink to it.

Both adapters delivered ACP updates in order. Hermes uses separate IDs for the approval and the tool result.

## Using WhatsApp, Email or other Channels

*Managed by the runtime*

While EVY is open on the host, a channel consumer listens for messages and wakes the agent. An MCP mailbox tool can read mail during a turn. The consumer must also receive incoming mail when no paired client is connected. The host owns the [schedule tool](#scheduling-tasks).

Each runtime keeps its WhatsApp and email credentials on the host where I linked the account. Linking the same number or mailbox on a second host moves the connection there. When the original host detects that its WhatsApp connection has been replaced, it stops listening and tells me another device took over. Another host can also link a channel of its own. The receiving host resolves the conversation before it runs the turn, then [copies the completed turn](#syncing-chats) to my other devices.

| When | What happens |
| --- | --- |
| EVY is closed | In the live WhatsApp self-chat test, a message sent while the Hermes bridge was stopped arrived once on reconnect. The phone showed one acknowledgment. On email, stock Hermes skipped replies that arrived while it was stopped. |
| A message arrives | Match the sender to my linked account and the reply to its task. For email, check the mail provider's DMARC result for the sender's domain before passing the message to the runtime. |
| I answer a quiz by email after it arrived on WhatsApp | My answer continues the same quiz. If I resend it, the quiz advances only once. |
| A schedule comes due | The schedule stores its reply channel. The host linked to that channel sends the prompt to its runtime. If the channel is unlinked, the reply goes to the EVY client. |
| I switch runtimes | At commit, the host logs out the previous runtime's channels. I link them again in the new runtime. [Switch sequence](#switch-sequence) |

### When a WhatsApp reply reaches a different host

When a host sends a scheduled question on WhatsApp, it records the linked account, chat and outgoing WhatsApp message ID alongside the EVY conversation and schedule run awaiting an answer. EVY syncs that record with the completed turn. If I quote the question, the receiving host uses the quoted ID to find it. If I just type “Tokyo”, it looks for an unanswered question for my linked identity in that chat. If several questions fit, it asks which one I mean.

If the receiving host has the matching question and its turn locally, it continues that conversation. Otherwise, if it has ever known another EVY host, it requests the missing record and turns from its currently paired hosts over their authenticated sync connection and checks again. Once it finds the question, it imports the turn and applies my answer once, using the incoming WhatsApp message ID to recognise redelivery.

If the conversation is still unresolved, the receiving host keeps my answer pending and tells me on WhatsApp that another host may have the question. I can bring that host online to retry, or explicitly start a new conversation with my message. EVY remembers whether it has ever known another host across restarts and revocation, and only contacts hosts that are still paired. On a host that has never known another EVY host, an unmatched message starts a new conversation immediately.

### Runtime support

Pin the two Pi forks and the patched Hermes release. Propose the changes upstream and drop each local patch when a release includes it.

| Channel behaviour | Pi | Hermes |
| --- | --- | --- |
| Proposed routing | Add an opt-in mode to `whatsapp-pi` and [`pi-mailbridge`](https://github.com/DumbMice/pi-mailbridge) that sends linked senders' messages into Pi's main session. Channel turns then use the same approvals, schedule tool and usage ledger as client turns. Accept mail from the linked sender after the DMARC check, even without a notification token. | Link my WhatsApp number and email address to one conversation in the `evy` profile. Reply on the channel I used. Save the mailbox position across restarts and mark mail seen after handling it. |
| Observed restart behaviour | `whatsapp-pi` saves the message ID before the turn and skips it on restart. A mid-turn crash loses the message. The fork should retry it once. | Replaying the second of two messages combined in one turn advanced the quiz twice. Saving both IDs in arrival order fixed that in the test. A crash after fetch could lose an incoming WhatsApp message. A crash after send duplicated the answer on either channel. [Bridge issue](https://github.com/NousResearch/hermes-agent/issues/29129) |
| Scheduled replies | The WhatsApp send tool chooses the message ID before sending so a quoted reply finds the question. The host keeps queued prompts until their runs start because Pi loses its queue on restart. | Send with `hermes send --to <platform>:<chat_id>`. |

With Hermes at `5736dd0e`, recovering only unread mail missed replies I had opened on another device. Tracking mailbox UIDs recovered both read and unread replies once. [Email recovery PR](https://github.com/NousResearch/hermes-agent/pull/162031) · [Mailbox tracking PR](https://github.com/NousResearch/hermes-agent/pull/163907)

### Draft recipes

| Setting | Pi | Hermes |
| --- | --- | --- |
| Runtime | 1.8.0 | v1.0.0 (`2e0157dd`) |
| WhatsApp | Pair by QR code. Test reconnect and logout with Baileys 7.2. Limit `getMessage` to messages the runtime sent. | Pair by QR code in bot mode. Pin `web_version`. The gateway pins Baileys `7.0.0-rc13`, which predates the 7.0.2 security fixes. |
| Email | Test the fork of `pi-mailbridge` 0.3.3 with IMAP and SMTP. | For Gmail, set `EMAIL_AUTHSERV_ID=mx.google.com`. |
| Profile storage | Resolve WhatsApp storage with `getAgentDir()`. Keep mail config and state in the Pi profile. Stop the mail watcher when switching runtimes. | Use the `evy` gateway profile. |
| Schedules | `evy-schedule` in `mcp.json` with `"exposure": "direct"` | `evy-schedule` under `mcp_servers` with `agent.disabled_toolsets: [cronjob]` |
| Access rules | Set each extension's sender allow list. | Set `WHATSAPP_ALLOWED_USERS`, `EMAIL_ALLOWED_USERS`, `group_policy: allowlist` and `require_mention: true`. |

Both recipes use a Gmail app password with two-step verification on personal accounts. Pin `caldav-mcp@2.6.0` for iCloud and `@bitbonsai/mcpvault@0.18.9` for local notes.

### Channel acceptance checks

- Run the Sunday quiz with EVY open and no paired client connected. Restart EVY, answer from the other channel and resend the answer. Verify the quiz advances once. Repeat with the answer sent while EVY is closed.
- In Hermes bot mode, send a reply from a separate WhatsApp account while the bridge is offline. Check delivery after reconnect for a first-time sender and a backlog over 100 messages. [Baileys backlog issue](https://github.com/WhiskeySockets/Baileys/issues/2954)
- Stop the Hermes gateway after it fetches a WhatsApp message and before it saves it. Verify that it recovers the message on restart. On WhatsApp and email, stop it after the transport accepts an answer and verify the recipient gets one copy.
- Check that an unknown sender cannot start a turn and that group messages follow the configured allow list and mention rule.

## Scheduling tasks

*Managed by EVY*

A Sunday quiz I set up in Pi still runs after I switch to Hermes. The host keeps the schedule and both runtimes use its MCP server. The Pi profile omits `pi-schedule` and the Hermes profile disables its built-in cron tool.

In Phase 1, the host trusts the model to decide when I’ve asked for a schedule and acts on its tool call. If I ask EVY to summarise an email that mentions a Sunday quiz, it summarises the email. If I ask it to schedule the quiz described in that email, it uses the details there to create the schedule.

The server offers `schedule_create`, `schedule_list`, `schedule_pause`, `schedule_resume`, `schedule_remove` and `schedule_run`.

Each schedule stores when to run, the prompt and where to send the reply. A schedule cannot store a shell command or script.
When a prompt comes due, the host marks it as scheduled and sends it to the active runtime over the local ACP session.
The runtime handles the prompt with its usual tool permissions. Pi cannot tell a scheduled prompt from one I typed, so the host blocks a scheduled run from creating or changing schedules.
The host records each due time once and logs the start time and result of each run. If EVY was closed on every host, the first host I open asks whether to run the missed prompt.
When clocks go back, 1:30 can occur twice. In other runtimes, an hourly job due at 1:30 runs once at each occurrence. Each next due time must be later than the run just handled. [Clock-change fix](https://github.com/stablyai/orca/pull/20179)
If multiple hosts share the same scheduled task and are online, the more capable host does the work and informs the less capable host beforehand.

EVY’s Hermes plugin passes the current turn’s reply destination to `schedule_create`.

## Using tools like Browsers

*Managed by the runtime*

| Task | What the profile needs | Candidates |
| --- | --- | --- |
| Summarise emails | Mailbox read access during a turn | The email channel's mailbox, or an IMAP / JMAP MCP server |
| Check flight schedules | Web search and page fetch. A browser for pages that need rendering. | Runtime web tools, [Playwright](https://playwright.dev/) locally, [Browserless](https://github.com/browserless/browserless) remotely |
| Quiz me | Conversation state, channels and EVY's schedule tool | Native, plus the schedule tool |
| Design a presentation | The runtime creates a five-slide deck in a format I can open. I can open the file from chat or receive it as a channel attachment. | Runtime file tools and the existing attachment flow. |
| Research | Search, fetch and a long turn that reports sources | Runtime web tools |

### Browsers

| Case | Behaviour to check |
| --- | --- |
| Local browser control | Require a fresh token on each launch. Other programs on the host can reach a localhost port. [Browser control token](https://github.com/stablyai/orca/pull/37938) |
| Importing cookies | Write through Chromium's cookie interface so the browser handles its write-ahead log. If the importer cannot restore every cookie for a site, leave that site's cookies alone so its sign-in survives. [Partial imports](https://github.com/stablyai/orca/pull/14191) · [Cookie identity](https://github.com/stablyai/orca/pull/15030) |
| Saved passwords | Other tools use the OS password vault in their desktop browsers. Their web clients and pages streamed to a phone have no vault. [Browser passwords](https://github.com/stablyai/orca/releases/tag/v1.4.250) |
| Locked keyring | On Hyprland, sway, river and niri, show a warning in Settings for any token saved without encryption. Check the Linux keyring after the first window opens. If macOS Keychain cannot answer, report that secrets are unavailable and finish launching. [Token storage](https://github.com/stablyai/orca/releases/tag/v1.4.219) · [Linux startup](https://github.com/stablyai/orca/pull/16912) · [macOS startup](https://github.com/stablyai/orca/pull/27441) |

### Calendar or notes

I can use an iCloud calendar during a task through [`caldav-mcp`](https://github.com/langmail/caldav-mcp) with an app password, or read local notes through [`mcpvault`](https://github.com/bitbonsai/mcpvault). [Calendars](tools.md#calendars)

### Open questions

- Can the runtime use my existing browser and app sign-ins for WhatsApp, email, calendar and notes? Which operating system permissions does it need?
- Does `caldav-mcp` handle iCloud tasks? Its documentation lists them as untested.

## Local model for simple offline tasks

*Managed by EVY*

Every host needs a local model for simple offline tasks. Test Apple's on-device models first. [llama.cpp](tools.md#models-and-costs) can also run Gemma 4 E2B and Qwen3.5 2B, though both often give incorrect answers. Run the local model in a separate process so EVY stays responsive if it hangs.

[EmbeddingGemma-300m](tools.md#models-and-costs) runs on iOS and Android and can select a model or skill for a request. It scored 63% in the first routing test against a 99% target. Larger models were too slow.

### Open questions

- How accurately do small local models call tools on the Phase 1 tasks?
- Can Apple's on-device models beat EmbeddingGemma-300m's 63% routing accuracy? What would it take to reach 99%?
- Which local model fits a low-cost host? The smallest [candidate](tools.md#running-models-locally) is 1.28 GB. The host's 1 GB RAM target excludes model weights.

## LLM Provider sign-in, model selection and fallback

*Managed by the runtime*

I sign in to a model provider through the runtime. Pi can choose a provider per request through a virtual model. Each Hermes profile sets its own model, provider and fallback.

## Usage ledger, costs and plan usage per turn

*Managed by EVY*

Each host records the turns it runs, even if I switch runtimes mid-month. When I ask what I spent today, this week or this month, EVY totals usage across all my hosts by default and tells me I can ask for a breakdown by host. A turn copied to another host counts once, on the host that ran it. Each ledger entry includes these details.

- Task and source (me, a schedule or a channel)
- Runtime, model and provider
- Token counts, estimated cost and sign-in type (plan, pay per use or local)

For plan accounts, the host reads how much of each limit I have used and when it resets. It takes a reading before and after the turn and caches each for one minute. The change in usage gives the task's share. Show plan usage in its own units. Dollar estimates use list prices. When the price is unknown, show "unpriced".

If several hosts use the same plan, EVY reports the provider's account-wide limit and remaining allowance once.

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

### Open questions

- Does Claude Code draw on the plan's 5-hour and weekly limits or a separate monthly credit? Accounts differ on what changed on 15 June 2026. Check the plan limits before and after a run.
- Does the Claude endpoint report a Fable limit? Where does a Grok plan report its limits?
- Where does each Claude Code bridge record usage? Check the runtime and Claude Code's own logs.
- How should paired hosts exchange ledger entries to produce the combined total?
- Known undercounts: Hermes sub-agent runs ([#92004](https://github.com/NousResearch/hermes-agent/issues/92004)) and Pi's pricing of OpenAI's dearer service tiers ([#12308](https://github.com/earendil-works/pi/issues/12308)).

## Permissions

*Managed by the runtime*

Pi runs tools, including shell commands, without asking by default. The starter profile needs an approval extension that sends the question to the host and blocks the command if I deny it.

Hermes session grants cover matching commands in one session. Permanent grants survive restart until revoked. In smart mode, an approval runs the command, a denial still offers the user a one-time override, and escalation or error opens the full approval menu.

A grant saved in an agent's terminal can survive a restart even when the client shows "Ask". Check what the runtime will allow. Refuse the turn if an older host would grant more access than the client requested. [Saved terminal grants](https://github.com/stablyai/orca/releases/tag/v1.4.258) · [Older hosts](https://github.com/stablyai/orca/pull/29442)

## GUI

I can manage EVY in chat or open either entry in Settings.

- **Agent runtime** shows the active runtime and lets me switch between Pi and Hermes.
- **Configure** shows my linked channels, connected accounts, current model and provider, and spending across my hosts. I can view spending by host, link or disconnect a channel or account, and change which actions need my approval.
