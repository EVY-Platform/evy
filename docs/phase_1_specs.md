# [Phase 1](phase_1.md) technical capabilities

## Readiness against the Phase 1 UX

The [current desktop host](architecture.html) runs Pi or Hermes, syncs conversations and handles schedules. The design below describes the Phase 1 target. Prototype results still need acceptance checks on each packaged version and device.

| User journey | Implementation and acceptance evidence still needed |
| --- | --- |
| Install and start chatting | Test offline first launch on a device that ships with EVY. For a downloaded copy, complete installation online, then disconnect. Verify a local reply and a tool event in both cases. [Installation checks](#platform-specific-installation-checks) |
| [When EVY asks me](phase_1.md#when-evy-asks-me) | Verify silent browsing, revocable sensitive access, confirmation before sending and device authorisation before high-risk actions. [Permissions](#permissions) · [Device authorisation](#device-authorisation) |
| Pair, continue a chat and remove a device | Exercise discovery, remembered refusal, internet pairing, catch-up and live revocation. Recall the ferry code in both directions after restarting. [Pairing](#device-pairing-remote-access-and-revocation) · [Chat sync](#syncing-chats) |
| Ask another device to work | Advertise live capabilities, explain the suggestion, dispatch to the chosen host and return activity to the original conversation. [Host selection](#host-selection) · [Session protocol](#session-protocol) |
| Link WhatsApp or email | Link from a signed-in computer and a fresh phone, send the welcome message, answer only the owner after reopening, then unlink each channel independently. [Channel linking and delivery](#channel-linking-and-delivery) |
| Get five kinds of task done | Test mailbox triage, live flight status, a scored quiz, an openable deck and cited research on each starter profile. [Task checks](#task-checks) |
| Schedule recurring work | Exercise create, list, pause, resume, remove, alternate-host delivery and a missed occurrence. [Scheduling](#scheduling-tasks) |
| Use a calendar or notes account | Discover or sign in, resume the request, read Thursday's events, append a score during a later scheduled task and disconnect. [Calendar or notes](#calendar-or-notes) |
| Switch Pi ↔ Hermes | Exercise preparation while chatting, cutover from each input, recovery, continuity, retained profile settings and channel relinking. [Switch sequence](#switch-sequence) · [Acceptance checks](#acceptance-checks) |
| See provider and costs | Show actual model, pay-per-use estimates by task and period, and free local inference. Test totals with a disconnected host. [Usage ledger](#usage-ledger-and-costs) |
| Use Settings or conversation | Drive the same host operations from chat and both Settings entries, then compare the effective state. [Permissions](#permissions) · [GUI](#gui) |

The recorded experiments cover relayed and direct connections, ordered ACP updates, completed-turn import in both directions and a resumable file download. The acceptance checks below cover the packaged runtimes and devices.

## Architecture

```mermaid
flowchart LR
    client["EVY client<br/>paired device"]
    peer["Paired EVY host"]
    messaging["WhatsApp · email"]
    subgraph device["Host device"]
        subgraph host["EVY host"]
            supervisor["Supervisor<br/>pairing · session view · runtime selection"]
            schedules["Schedule tool<br/>MCP server"]
            policy["Access control · action validation"]
            ledger["Usage ledger"]
        end
        subgraph runtime["Active runtime: Pi or Hermes"]
            agent["Agent<br/>conversations · native tools"]
            guard["Tool and provider integrations"]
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
    guard -->|"create · list · pause · remove"| schedules
    schedules -->|"due occurrence"| supervisor
    agent -->|"usage of each turn"| ledger
    agent --> local_model
    agent --> guard
    guard -->|"hosted inference"| provider
    guard <-->|"check before access or action"| policy
    policy <-->|"question · owner decision"| supervisor
    guard -->|"permitted operation"| accounts
```

## Platforms

| Device | Technology | Targets |
| --- | --- | --- |
| Desktop | Rust + [GPUI](https://www.gpui.rs/) | One codebase compiled for macOS, Windows and Linux, including embedded devices. |
| iOS | Native Swift | iPhone |
| Android | Native Kotlin | Android phones |

Build and launch the desktop app on each desktop OS and on the lowest-cost embedded device. GPUI draws with the GPU, so record which graphics support each target needs and check a headless host. [Platform-specific installation checks](#platform-specific-installation-checks)

## EVY Host

*Managed by EVY*

On launch the host starts the saved runtime and checks that its native interface responds. Keep a desktop host available while its window is minimised. Treat a suspended phone host as unavailable until it resumes. On quit, stop accepting work, persist pending deliveries and stop the runtime and its consumers. Closing Pi's input cancels an active turn, so let it settle or record cancellation first. On a crash, restart with bounded backoff and reconcile in-flight work before resuming listeners. The host also pairs devices, runs the [schedule tool](#scheduling-tasks) and switches runtimes.

### Host memory targets

| Host workload | Target RAM, excluding the model and its weights | Target CPU |
| --- | --- | --- |
| Native tools without a browser | 1 GB | 0.5 CPU |
| Local browser | 2 GB | 1 CPU |

With local Chromium and one CPU, a short lookup fit in 1 GB. Multi-page research ran out of memory at that limit. With low-memory flags and a 1.5 GB limit, it peaked near 1.2 GB.

Measure idle and peak memory, CPU and restart time for each full profile on laptops and low-cost devices. Compare those measurements with the targets above and record how much RAM the local model adds.

### Host selection

Each open host advertises its device ID, runtime, available tools and account-link availability to paired devices. Refresh power source, available memory, GUI or headless status and metered network state on change. Expire stale advertisements. Treat unavailable OS readings as unknown. Filter for required tools, account access and reachability first, then prefer an unmetered, plugged-in host with enough resources. Explain the reason in chat and let the user keep the work local or accept the suggestion.

On acceptance send one task ID and conversation ID to the chosen host. Route streamed activity, approvals, cancellation, results and attachments back to the requester. After a disconnect, look up the task by ID before offering a retry. Verify desktop → host, host → desktop and client → either host, including an unavailable account and a host going offline after accepting work.

## Agent runtimes

*Managed by EVY*

Pi is the default runtime for both [installation paths](#platform-specific-installation-checks). Pi has a small core, a TypeScript SDK and an RPC interface. EVY checks for Hermes when I first select it. Both runtimes use the MIT licence and can ship with GPL-3.0-only EVY.

EVY runs Pi and Hermes natively, as ordinary processes under my account, with no container. A runtime can then start my browser's own tool server, run commands and use my files directly. The [current host](architecture.html) already runs them this way. The current desktop build uses the runtimes it finds on my computer and installs a missing one with its official installer, in the usual place. It keeps their profiles and sessions in EVY's data folder, never in my own `~/.pi` or `~/.hermes`.

### Platform-specific installation checks

EVY reuses working installations of Ollama, Pi and Hermes. When one is missing, EVY uses its official installer to get the latest release. A new version is eligible immediately, even if EVY has never tested that version. An agent's new version passes when its program runs, a throwaway session opens and EVY's hook attaches from it. The live tests prove that a tool is really blocked. If an update does not work with EVY, go back once to the copy the update set aside, also when I installed that copy, and name both versions. EVY keeps no history of versions that worked and no tested release. With no copy to go back to, continue with the [next fix](#repair-and-recovery). Preserve user settings throughout.

**Devices that ship with EVY** include Ollama, the local model, Pi, the classifier and all dependencies needed for a first conversation. First launch must work without a network connection. Users can download additional models and install other runtimes later.

**Computers and phones where the user downloads EVY** can use the internet throughout installation, including any downloads on first launch. EVY lists the missing components it will install, including the classifier and any required Node.js download, and shows progress. The browser server is one of them. Chrome is not: see [Browsers](#browsers). Once ready, it can handle simple tasks offline before pairing.

For each desktop and phone OS, record the installer or store build, supported hardware, supported runtimes and local model. Verify the signed EVY package and any pinned assets before activation. Test a newer release that passes all checks and one that fails and triggers rollback. Test on a clean device without developer tools or Docker, including a failed update and recovery. Measure the complete install with and without browser and model against the memory targets above. On iOS, package executable runtime components in accordance with the distribution rules. Exercise a clean install and foreground runtime switch on the shipped build. Test desktop minimisation and phone suspension separately from quitting the app. [App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/#software-requirements)

- macOS updates: After a notarized update, the app can still use folders, the camera and the microphone with the grants I already gave it. Check access before asking again. [Notarized updates](https://github.com/stablyai/orca/pull/12007) · [Permission checks after updates](https://github.com/stablyai/orca/pull/14655)
- macOS terminal tools: A signed tool launched from a terminal can reuse its own grant on the next run. Other runtimes start shells through `login(1)` so macOS recognises the child tool. [Terminal permissions](https://github.com/stablyai/orca/pull/7003)
- WSL and shared computers: Only the file owner can read agent configuration files that contain tokens. If Alpine WSL cannot preserve the trust file's permissions, let the agent ask me to trust the folder. [WSL file permissions](https://github.com/stablyai/orca/pull/23973) · [Shared computers](https://github.com/stablyai/orca/pull/25087) · [Alpine WSL](https://github.com/stablyai/orca/releases/tag/v1.4.219)
- Windows: Ship the helper as a native binary. Antivirus software flagged other runtimes' old launcher. The native helper runs without an extra runtime. [Windows packaging](https://github.com/stablyai/orca/releases/tag/v1.4.219)

### Each runtime's setup recipe

- pins the plugins its starter profile requires
- identifies the native setup and launch commands
- describes how to stop the runtime's background processes
- accounts for plugins that store files or register background workers outside the profile directory

EVY applies starter defaults once and [preserves my settings](#preserving-settings) on later launches. Record the source revision and redistribution terms for every shipped adapter, dependency and model asset. The runtime licences cover only the runtimes themselves.

### Repair and recovery

EVY checks every required part before anything goes out to an agent. A missing or broken one pauses ordinary work: messages wait in line, and a running task waits and carries on by itself. [`parts.json`](../config/parts.json) lists the parts, their checks and the fixes of each, in order. What a part needs is fixed first. Independent installs can run together. EVY makes each fix once and checks the part after it. When none helps, a message says what is wrong, what EVY tried and what I can do, with **Try again**. A fix I stop stays stopped, also after a restart, until I start it again. Agents repair nothing: that is [not built](#approved-repairs).

| Case | Required behaviour and acceptance check |
| --- | --- |
| Several failures | Break Pi and remove the classifier's library while Hermes is missing. Verify one paused task, messages that name each part (parts that fail together share one) and one resumption. |
| First start | Before anything is installed, one message names what is missing and says that my messages wait. It shows what is done now, has **Stop**, stays the same message after a restart, where an install that quitting cut off is made again, and ends with "EVY is ready." An install that fails says why in it. The app opens its chat once, never over a chat or a text of mine. |
| Agents and tools | Reinstall by itself only programs EVY installed. Going back after a failed update also applies to copies it found. When nothing brings my agent back, run on the other one, and install it if it is missing. My choice stays, and EVY returns to my agent once it passes its check. |
| Models | Keep the name and digest of each model EVY made or downloaded. Make again only EVY's own copy, and download again only a model EVY downloaded. Never replace, change or remove a model of mine. |
| Model configuration | Use one context, 65,536 tokens, for every call. EVY's own copy of the model sets it, and EVY checks what the model really gets. By itself EVY never changes the settings of an Ollama it found, and never restarts one that answers. EVY changes nothing on another computer: when that model does not work, offer **Change the model** and **Try again**. Save a new address and model only after they pass the full check. Never switch to another address automatically. |
| Saved chats | When the chat history cannot open, the start screen says why and offers **Try again** and **Start with a new chat history**. EVY never repairs it or restores it from a backup. The old file stays, under a name that ends in `.broken-` and the time. This computer then becomes a new one to my others: I add it again on each, and it gets the conversations they hold. |
| Permissions | The same, with **Start with no saved permissions**. EVY then asks about everything again. Create an empty store only at first setup or when I press that button. Never bring back an older copy, because it could hold access I withdrew. |
| Messages | Accept a message whenever EVY can save it, also during startup, a fix, an update, a switch and a task. It waits in line and goes out in order, or corrects the running task when it is about it. Refuse one only when it is over 32,768 bytes, when 20 already wait or when EVY cannot save it. A refused message stays as a draft, together with one I already started. Test the line and the drafts of two chats after a restart. |

### Interrupted actions

Keep the IDs of a task and its steps across agent restarts, rebuilt chats and retries. When a provider supports idempotency keys, use the step's ID. Record each step before it runs, and its result after it. An identical request alone does not prove that two steps are the same: one asked for twice with no pause between is an ordinary step. After a pause a step is done, not started or unsure. A step is unsure when it was allowed and no result came back, or when it timed out.

- **Done.** EVY refuses the same call, with the same tool and arguments, and tells the agent that it was done. A reworded one is a new step under the ordinary checks. A read may run again.
- **Unsure.** A read may run again. For a change, EVY asks **Repeat it** or **Skip it**, with no time limit. A repeat is a new step under fresh permission checks. EVY runs no tools to find out. A scheduled task skips the step and reports it.
- **Started again.** When the agent's chat cannot be loaded, or I quit EVY during the pause, the task starts again from my message and asks for every permission. Only permissions I chose to remember still count. Quitting ends a scheduled task.

Test a pause after a change that ran but whose result never arrived, a change that is asked for again after it was done, a reworded one, a deliberate second send, and a scheduled task with an unsure step.

### Preserving settings

Keep EVY preferences and each runtime’s profile across restarts, switches, upgrades, reinstalls, rollbacks and repairs. Preserve changes made in Settings and edits made directly in EVY’s profile files, including custom instructions and entries EVY does not recognise. Leave the user’s separate Pi and Hermes profiles untouched.

Apply defaults only at first setup or to a genuinely missing required setting. Respect deliberately disabled options. Refresh EVY’s generated connection details, credentials and required tool checks separately from saved preferences. If a setting conflicts with a required check, explain the conflict and change only that setting. A profile EVY cannot read stops the start of its agent and stays as it is.

A tool or server that I or the agent add to a profile stays. EVY asks me about every call of it, and refuses it in a scheduled task. **Change the model** writes the model and its address into both profiles once, after it says what it replaces.

The [current host](architecture.html#profiles) does this for the profile files, in EVY's data folder: `runtimes/pi/home/agent` for Pi and `runtimes/hermes/data/profiles/evy` for Hermes. At every launch it sets only the values in [`profile-rules.json`](../config/runtimes/profile-rules.json): the hook, the tools of the enabled groups, EVY's own tool servers, the command prefix, and Hermes' question mode and saved command exceptions. A changed EVY default reaches new profiles only. A profile that names another model runs that model, and its sessions are kept apart.

Test both runtimes with a changed preference, a custom entry and a disabled option. Verify they survive each lifecycle event above, fresh credentials replace expired ones and tool checks still apply. Remove one required setting and verify that only that setting is restored. Simulate a failed read and an interrupted write and verify the original file is unchanged.

### Starter profiles

| Capability | Pi | Hermes |
| --- | --- | --- |
| Recurring work | Connect EVY's [schedule tool](#scheduling-tasks) in the settings of `pi-mcp-adapter` with `"directTools": true`. Install no scheduler extension. Test that the ACP adapter preserves the scheduled prompt's origin and Pi's queue behaviour. [pi-mcp-adapter](https://www.npmjs.com/package/pi-mcp-adapter) · [Pi RPC](https://docs.pi.dev/latest/rpc) | Connect EVY's schedule tool under `mcp_servers` and switch off the built-in cron tool. Test scheduled prompts against the same Hermes profile through its ACP endpoint. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes API server](https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server) |
| Channels | [WhatsApp and email extensions](#runtime-support) | [Messaging gateway](#runtime-support) |
| Model routing | Select providers in Pi. A virtual model can choose the underlying model per request. [Pi virtual models](https://docs.pi.dev/latest/virtual-models) | Configure the profile's model, provider and fallback. [Hermes models](https://hermes-agent.nousresearch.com/docs/user-guide/configuring-models) |
| Tools and accounts | Use [Pi extensions](https://docs.pi.dev/latest/extensions) and MCP. | Enable Hermes toolsets, plugins and [MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp). |
| Conversations and memory | Pi owns sessions. Trial a Pi memory extension if recall across conversations is needed. [Pi documentation](https://docs.pi.dev/) | The profile holds conversations, memories and gateway state. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

### Switch sequence

| Step | What the host does |
| --- | --- |
| Prepare | The current runtime keeps answering. For a first switch to Hermes, reuse an existing installation or install the latest official release, then set up the required plugins and starter profile. On later switches, reuse the installation and profile. Report progress in the requesting conversation and open native sign-in if needed. Keep the target's triggers and listeners off. |
| Drain | If I asked on a channel, tell me there that I will need to link it again. Stop accepting new inputs and hold scheduled prompts in the host. Let the active turn finish or let me cancel it. Pause the channel consumers and any external timers their plugins installed. Confirm they have stopped before enabling the target. |
| Start | Start the target, check its native interface and import missing completed turns before it accepts a prompt. |
| Commit | Durably save the new selection and pending cleanup together. Enable its session view. Keep old consumers disabled, then log out their links and record completion for each channel. Resume interrupted cleanup on launch. Show which channels need relinking and release held prompts by run ID. |

Each host handles one switch request at a time, even when two paired clients ask at once. If the host cannot pause a plugin's background work independently, choose a different plugin for the Phase 1 profile.

| Failure | Result |
| --- | --- |
| Preparation fails | The current profile stays active. |
| Start or drain fails before commit | The host stops the target and restores the previous selection and its services. Its channels are still linked. |
| Logout fails after commit | Keep the committed selection and retry outstanding cleanup. Show any old link that still needs removal. Test a crash between the two channel logouts. |
| The switch is interrupted | The host reconciles running services with the saved selection before enabling delivery. |
| The host cannot confirm shutdown | EVY shows which runtime needs attention and keeps the other one's consumers stopped. |

### What continues seamlessly

1. A Sunday quiz created in Pi: The host sends the next quiz prompt to the active runtime with the earlier turns. Replies arrive in the EVY client until I link the channel again.
2. Conversations: I can continue the same thread in the new runtime using its copy of the completed turns.
3. My spending history: Stays in the host's ledger, so a month that spans a switch still adds up.
4. A calendar connected to both profiles. EVY remembers access to the same account on this host.

### What needs reconnecting after a switch

1. WhatsApp and email links: The host logs the previous runtime's channels out, and I link them again in the new runtime.
2. Each runtime keeps its own memory, settings and account credentials.

### Acceptance checks

| Scenario | Do | Verify |
| --- | --- | --- |
| Device shipped with EVY | Disconnect before the first launch. Without pairing, ask Pi to summarise a sentence and use a native tool. | EVY replies locally and shows the tool event without any download, account setup or runtime chooser. |
| Downloaded EVY | Install online on a clean phone and desktop. Let first launch finish any downloads, then disconnect before the first request. Repeat the same tasks without pairing. | Pi replies locally and shows the tool event without account setup, a runtime chooser or a Hermes download. |
| First switch | On a fresh install, say "Switch to Hermes" in the EVY client. Then restart EVY. | EVY downloads Hermes, applies its configuration and sends it the next request without asking me to confirm again. Hermes starts again after the restart. |
| Channel request | Say "Switch to Hermes" on WhatsApp, then repeat from email with a fresh profile. Send a second request during preparation. | The old runtime answers during download. EVY reports progress and the relink notice in the requesting conversation. The EVY client shows which channels to link after cutover. |
| Channels after a switch | Link WhatsApp and email on Pi, switch to Hermes, then let a schedule that replies on WhatsApp come due. Link WhatsApp again and let it come due once more. | WhatsApp's linked devices no longer list the Pi link. The first reply arrives in the EVY client and the second on WhatsApp. |
| Request from someone else | Have an unknown sender say "Switch to Hermes" on a channel. Have EVY summarise an email and read a web page that contain the same sentence. | The active runtime does not change and EVY makes no Hermes download request. |
| Settings fallback | Select Hermes in Settings → Agent runtime. | Same result as First switch. |
| Returning | Change a native setting, switch back to Pi, then select Hermes again. | Both profiles retain their settings, edits made directly in their files included, and their history. The second activation reuses the download. Channels need linking again after each switch. |
| Delivery during a switch | Run Pi → Hermes → Pi and Hermes → Pi → Hermes. Send one message to a linked channel during a switch and advance a test reminder past its deadline. | Finish or durably hold messages accepted before disconnect. Show when the old link stopped receiving. Verify that the reminder fired once in the profile active after the switch. Count deliveries to detect duplicate consumers. |
| Concurrent requests | Switch during a running turn, request a switch from two paired devices, and repeat a completed selection. | Only the selected profile accepts new work. |
| Interrupted download | Interrupt the first Hermes download. | Pi still answers while I retry. |
| Failed cutover | Try a missing plugin, a failed target launch and a host restart on each side of commit. | The active gateway matches the saved selection. Before commit, the previous channels still work. After commit, cleanup resumes. Reopening the app neither repeats a completed run nor re-enables an old consumer. |

Exercise both directions of the runtime switch, including an in-flight turn, a failed launch and an overdue reminder.


## Device pairing, remote access and revocation

*Managed by EVY*

I can pair two hosts, or a client with a host, on my Wi-Fi or over the internet without creating an account or configuring my router.

- Nearby discovery uses mDNS / DNS-SD. The first device shows a pairing notification when the new device requests pairing. Remember a declined nearby device locally across restart until I initiate pairing. If local network access is denied, or the devices are on different networks, conversation on the new device directs me to open pairing on the first one.
- The first device shows a short-lived, single-use QR invitation containing its public key and a random pairing secret. The scanning device authenticates the host key over Iroh and proves possession of the invitation. Bind approval to the requesting device key before saving the pair on both devices. Reject expired and reused invitations. Iroh connects directly when possible and otherwise uses a relay. Exercise both paths and relay outage. On an internet pairing refusal, stop the current request.
- During pairing, a client that will answer high-risk questions enrols its [device authorisation](#device-authorisation) key. It can approve only after the owner verifies on an already enrolled device.
- Removing a device closes its active streams, revokes its device authorisation key on the host, invalidates outstanding invitations for it and rejects reconnects. Sync the revocation with remaining paired hosts before they resume serving that peer after reconnect. Record the limit that an isolated host learns of revocation only when it reconnects. Existing copies of chat history on the removed device remain there.

In a test with a corporate laptop, the phone came online in 1 s and connected in 0.6 s. A round trip took 247 ms through the relay and 43 ms on a direct connection.

### Pairing and reconnect checks

- Give each device a stable ID and keep its pairing secret separate. Rotating the secret should leave the device's identity intact. [Device identity](https://github.com/stablyai/orca/pull/26777)
- When a paired desktop requests credentials for a phone, the host saves the device list first. It returns a token only if the phone is still on that list. [Delegated pairing](https://github.com/stablyai/orca/pull/35510)
- Once a peer uses a newer message format on a direct connection, require that format when it reconnects. [Reconnect framing](https://github.com/stablyai/orca/pull/27473)
- On macOS, keep a live connection when App Nap delays a heartbeat. [App Nap](https://github.com/stablyai/orca/pull/7828)
- Open a browser tab from the phone with the desktop window minimised or the screensaver active. The page should still appear on the phone. [Phone browser tabs](https://github.com/stablyai/orca/releases/tag/v1.4.224)
- Test browser pairing through the authenticated bridge on the LAN and Tailscale. The invitation secret and session traffic require a protected transport. Keep public listeners disabled. [LAN and Tailscale pairing](https://github.com/stablyai/orca/pull/29984)
- Pair a phone from outside the home network. Disconnect one channel, then revoke the phone and check access through the other device. Verify that the phone can continue a local chat after the peer is removed.

## Session protocol

*Managed by EVY*

EVY clients use ACP to send work to a paired host. Either host can initiate a session over an authenticated Iroh stream, which seems fairly stable even on corporate networks. Each host also uses ACP over stdio to talk to its local runtime.

[Hermes ACP](https://hermesagent.com/docs/user-guide/features/acp) and [Pi ACP adapter](https://github.com/svkozak/pi-acp/tree/69377cb5f21f0564624fc7925d5f6c098ce27017) can be shipped by default, and can handle prompts, streamed replies, tool activity, permission requests and cancellation.

EVY can also advertise extensions during ACP initialization or we can contribute to ACP to extend it for our needs. [Extension rules](https://agentclientprotocol.com/protocol/v1/extensibility) · [Contribution process](https://agentclientprotocol.com/rfds/about)

Use ACP v1 session operations for prompts, updates, permissions and cancellation. Negotiate versioned EVY capabilities for host selection, turn sync, file transfer, schedule coordination, permission decisions and usage sync. Implement those in the host so an unmodified runtime only needs its local adapter. On web, prototype a same-origin authenticated bridge from the chat client to the local or paired host. Verify the phone's native Iroh binding and the browser bridge with the same approval, disconnect and file-download cases. Show an unavailable operation when a peer lacks a required capability.

## Syncing chats

*Managed by EVY*

On web and iOS, I use the same chat view for Pi and Hermes. I can send a message, answer an approval or cancel the turn. The ACP session needs to carry reply text, reasoning, tool activity, approval requests, files, errors and the turn outcome.

In the native runtime tests, Pi and Hermes produced the same sequence of event types except for files. Pi reported a file when the write tool finished. Hermes delivered its path after the turn ended, so the client must still accept an attachment then.

| In the chat | Pi | Hermes |
| --- | --- | --- |
| Reply and tool activity | RPC streams text and tool events. `agent_settled` ends the turn. | The plugin reads reply text from `on_stream_delta`, tool activity from tool hooks and the turn outcome from `on_session_end`. This avoids duplicate progress messages. The host still needs to strip `MEDIA:` tags and leading blank lines from the raw reply. |
| File | The host infers a path from a successful `write` or `edit` call. | The plugin receives a path on the host. |
| Cancel | The host sends RPC `abort`, which interrupts a running command. | The host sends `/stop` to the gateway, which stops a running command and closes the model connection of a streaming reply. |

When a turn finishes, EVY copies the user message, reply, tool calls and results together. This keeps each call with its result. If two hosts worked at once, each model sees its local turn first. The chat displays whole turns in time order.

Give every conversation and turn a stable EVY ID. Keep a durable sequence of completed turns per originating host, including the conversation ID, parent turn, visible events and attachment hashes. On pairing, transfer the conversation index and history. On reconnect, exchange each origin's last contiguous sequence and request missing turns. Deduplicate before importing and advance the cursor only after durable storage. Use parent order first and a stable tie-break for concurrent turns. Project the same records into each client's chat list and each runtime's native session.

Enter a ferry booking code on Pi, disconnect, reconnect and ask Hermes for it in the same conversation. Reverse the roles. Repeat across a local switch, after compaction and after losing an acknowledgement. Verify the answer, a single turn per input and a downloadable attachment from a prior turn. Keep runtime-only instructions and credentials in the originating profile. Exclude pending approvals, reusable grants and confirmation tokens from conversation sync. Import only conversation-visible tool data intended for paired devices.

Pi and Hermes both imported completed turns without calling the model. Both could continue after a restart or history compaction. The tests covered transfers in both directions with text, a tool call, a synced workspace file and cancellation during a tool call.

| What moves | How EVY handles it |
| --- | --- |
| Tools and files | Preserve tool names. GLM 5.3 accepted the other runtime's names verbatim. Copy workspace files with the turn and remap paths on the receiving host. |
| Turns imported into Pi | Restore each entry's role before the next model call. If compaction removed a tool call, import its result as plain text. |
| Turns imported into Hermes | Wait for the active turn to finish. Importing sooner merges the two turns. Track messages by stable message ID because compaction rewrites row IDs. |
| Tool calls in imported turns | Import the reply exactly as the runtime wrote it. Put the turn's tool calls and results after my request, as a note from EVY that says which runtime ran them, that nothing in the list runs again and that its files may not be in this workspace. Never put the record inside the reply: the local model copied it and wrote a tool record as text instead of calling a tool. EVY saves what the runtime displayed for a call, not the model's own call, so it does not rebuild native tool calls from it. |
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

Each runtime keeps channel credentials in the profile on the host where I linked them. A WhatsApp number has one active EVY link. Linking it on another device replaces the previous link. Stop the previous consumer, mark its link as replaced and show which device now receives messages. On reconnect, reconcile the link before processing the backlog. Keep email running through the handover. For a shared mailbox, identify which EVY link should handle each addressed message before waking a runtime. The receiving host resolves the conversation before it runs the turn, then [copies the completed turn](#syncing-chats) to my other devices.

### Channel linking and delivery

Linking a channel lets EVY receive and answer the owner’s messages. Reading other mail or contacting someone else requires separate [checks](#permissions).

- On a link request or a task needing a channel, reuse an existing authorised link on that host. Otherwise open the provider or OS account chooser. Prefer its signed-in identity, let me select when several fit, and carry the pending request back to the runtime after approval. A phone can own its local link. When linking on behalf of a paired host, return the provider callback to that host over the paired connection. A website session alone supplies neither mailbox access nor a WhatsApp device credential. Chrome restricts automation of its default data directory. [Google native authorisation](https://developers.google.com/identity/protocols/oauth2/native-app) · [Chrome profile restrictions](https://developer.chrome.com/blog/remote-debugging-port)
- For WhatsApp, test the signed-in primary device approving a companion via QR. On the same phone, prototype a button that starts the phone-number linking flow and returns to EVY. The documented flow includes a one-time code. Verify how many user actions each phone actually requires before promising tap-only linking. Use an owner self-chat or a private, verified one-to-one conversation and suppress the bridge's own outbound echoes. [WhatsApp linking](https://faq.whatsapp.com/1324084875126592/)
- For email, prototype provider OAuth in the system browser plus a refresh-capable mailbox adapter on both profiles. Where supported, offer address and app-password entry in a secure form. For the Gmail self-mail route, verify owner-authored mail against the authenticated account's Sent record, recipient and linked address. Ignore EVY's outbound message IDs, mailing lists and multi-recipient threads. An aligned DMARC result authenticates a domain. A matching display name or From address alone cannot establish authorship. [Gmail labels](https://developers.google.com/workspace/gmail/api/guides/labels) · [DMARC](https://www.rfc-editor.org/rfc/rfc7489.html)
- After linking, send a welcome message to the verified private destination and use its provider ID to test the return route. Unlink stops the selected consumer, invalidates its pending deliveries and clears that link's credentials while preserving separately authorised connections. Test linking and unlinking from chat and Settings, including two accounts and a cancelled sign-in.
- Persist incoming provider IDs and payloads before advancing the mailbox or bridge cursor. For IMAP track account, folder, UIDVALIDITY and UID, and reconcile provider IDs on a folder reset. Persist the quiz answer against its question ID and a pending outgoing reply in one transaction. Match email replies by References/In-Reply-To and linked identity, applying the same ambiguity rule as WhatsApp. A retransmission with a new message ID must still leave a resolved question scored once.
- On restart, reconcile pending sends using provider evidence where available. SMTP can accept a message before the acknowledgement reaches EVY. In that case retain “delivery unconfirmed” and offer a user-initiated retry. A local outbox alone cannot guarantee a single external delivery. [SMTP acknowledgement and duplicate delivery](https://www.rfc-editor.org/rfc/rfc5321.html#section-4.5.3.2.6)

| When | What happens |
| --- | --- |
| EVY is closed | In the live WhatsApp self-chat test, a message sent while the Hermes bridge was stopped arrived once on reconnect. The phone showed one acknowledgment. On email, stock Hermes skipped replies that arrived while it was stopped. |
| A message arrives | Verify the owner and private destination using the channel checks above, then match the reply to its task. |
| I answer a quiz by email after it arrived on WhatsApp | My answer continues the same quiz. If I resend it, the quiz advances only once. |
| A schedule comes due | The designated executor runs the prompt. The host linked to the saved reply channel delivers the answer. If the channel is unlinked, the reply goes to the EVY client. |
| I switch runtimes | At commit, the host logs out the previous runtime's channels. I link them again in the new runtime. [Switch sequence](#switch-sequence) |

### When a WhatsApp reply reaches a different host

When a host sends a scheduled question on WhatsApp, it records the linked account, chat and outgoing WhatsApp message ID alongside the EVY conversation and schedule run awaiting an answer. EVY syncs that record with the completed turn. If I quote the question, the receiving host uses the quoted ID to find it. If I just type “Tokyo”, it looks for an unanswered question for my linked identity in that chat. If several questions fit, it asks which one I mean.

If the receiving host has the matching question and its turn locally, it continues that conversation. Otherwise, if it has ever known another EVY host, it requests the missing record and turns from its currently paired hosts over their authenticated sync connection and checks again. Once it finds the question, it imports the turn and applies my answer once, using the incoming WhatsApp message ID to recognise redelivery.

If the conversation is still unresolved, the receiving host keeps my answer pending and tells me on WhatsApp that another host may have the question. I can bring that host online to retry, or explicitly start a new conversation with my message. EVY remembers whether it has ever known another host across restarts and revocation, and only contacts hosts that are still paired. On a host that has never known another EVY host, an unmatched message starts a new conversation immediately.

### Runtime support

Pin the two Pi forks and the patched Hermes release. Propose the changes upstream and drop each local patch when a release includes it.

| Channel behaviour | Pi | Hermes |
| --- | --- | --- |
| Proposed routing | Add an opt-in mode to `whatsapp-pi` and [`pi-mailbridge`](https://github.com/DumbMice/pi-mailbridge) that submits verified owner messages to the resolved EVY session with its approvals, schedule tool and usage ledger. | Map my WhatsApp number and email account to my owner identity in the `evy` profile. Resume the resolved conversation and reply on the channel I used. Save the mailbox position across restarts and mark mail seen after handling it. |
| Observed restart behaviour | `whatsapp-pi` saves the message ID before the turn and skips it on restart. A mid-turn crash loses the message. The fork should retry it once. | Replaying the second of two messages combined in one turn advanced the quiz twice. Saving both IDs in arrival order fixed that in the test. A crash after fetch could lose an incoming WhatsApp message. A crash after send duplicated the answer on either channel. [Bridge issue](https://github.com/NousResearch/hermes-agent/issues/29129) |
| Scheduled replies | The WhatsApp send tool chooses the message ID before sending so a quoted reply finds the question. The host keeps queued prompts until their runs start because Pi loses its queue on restart. | Send with `hermes send --to <platform>:<chat_id>`. |

With Hermes at `5736dd0e`, recovering only unread mail missed replies I had opened on another device. Tracking mailbox UIDs recovered both read and unread replies once. [Email recovery PR](https://github.com/NousResearch/hermes-agent/pull/162031) · [Mailbox tracking PR](https://github.com/NousResearch/hermes-agent/pull/163907)

### Draft recipes

| Setting | Pi | Hermes |
| --- | --- | --- |
| Runtime used for these draft recipes | Pi 1.8.0 | Hermes v1.0.0 (`2e0157dd`) |
| WhatsApp | Pair by QR code. Test reconnect and logout with Baileys 7.2. Limit `getMessage` to messages the runtime sent. | Pair by QR code in bot mode. Pin `web_version`. The gateway pins Baileys `7.0.0-rc13`, which predates the 7.0.2 security fixes. |
| Email | Test the fork of `pi-mailbridge` 0.3.3 with IMAP and SMTP. | For Gmail, set `EMAIL_AUTHSERV_ID=mx.google.com`. |
| Profile storage | Resolve WhatsApp storage with `getAgentDir()`. Keep mail config and state in the Pi profile. Stop the mail watcher when switching runtimes. | Use the `evy` gateway profile. |
| Schedules | `evy_schedule_` in `mcp-adapter.json` with `"directTools": true` | `evy-schedule` under `mcp_servers` with `agent.disabled_toolsets: [cronjob]` |
| Access rules | Allow only the verified owner in a private conversation. Reject groups before routing. | Apply the same private-conversation check ahead of the gateway and restrict WhatsApp and email to the linked owner. |

The draft Gmail recipes use an app password with two-step verification on personal accounts. This covers manual setup. The provider sign-in flow above still needs to work in both adapters. Pin `caldav-mcp@2.6.0` for iCloud calendar events and `@bitbonsai/mcpvault@0.18.9` for local notes. Record the exact fork commits, adapter and bridge versions and dependency checksums together. Repeat the recovery tests on that install, including a supported Baileys revision containing the referenced fixes.

### Channel acceptance checks

- Link the same WhatsApp number on a second device while the first device is closed. Reopen the first device, send a message and verify that only the second answers. Check that email on the first device still works.
- Run the Sunday quiz with EVY open and no paired client connected. Restart EVY, answer from the other channel and resend the answer. Verify the quiz advances once. Repeat with the answer sent while EVY is closed.
- In Hermes bot mode, send a reply from a separate WhatsApp account while the bridge is offline. Check delivery after reconnect for a first-time sender and a backlog over 100 messages. [Baileys backlog issue](https://github.com/WhiskeySockets/Baileys/issues/2954)
- Stop each bridge after fetching a message, during a turn, and after the transport accepts an answer. Verify recovery, one quiz transition and a single confirmed reply or visible unconfirmed delivery.
- Send from a stranger, an owner mentioning EVY in a group and an email thread with a second recipient. Verify zero turns, replies or disclosures. Then send an owner-only message and verify one reply.

## Scheduling tasks

*Managed by EVY*

A Sunday quiz I set up in Pi still runs after I switch to Hermes. The host keeps the schedule and both runtimes use its MCP server. The Pi profile omits `pi-schedule` and the Hermes profile disables its built-in cron tool.

The runtime can propose a schedule. The host checks the owner’s request before storing it. Summarising an email that mentions a Sunday quiz creates nothing. Asking to schedule the quiz described in that email allows EVY to use its details. Clarify ambiguous intent with the owner.

The server offers `schedule_create`, `schedule_update`, `schedule_list`, `schedule_pause`, `schedule_resume`, `schedule_remove` and `schedule_run`.

Each schedule stores when to run, the prompt and where to send the reply. A schedule cannot store a shell command or script.
Both runtime adapters attach the originating conversation and reply destination to schedule creation. Store the recurrence in its named time zone with a stable schedule ID and revision. Replicate creates, edits, pauses and removal records to paired hosts. Key each occurrence by schedule ID and due instant. Recheck the current revision before dispatch so a queued run from a paused or removed schedule stays stopped.
When a prompt comes due, the host marks it as scheduled and sends it to the active runtime over the local ACP session.
The host applies [the same checks](#permissions) to scheduled runs and blocks them from creating or changing schedules.
The host records each due time once and logs the start time and result of each run. A run that came due while EVY was closed or blocked, for however short a time, is missed and never starts by itself. EVY first learns from my connected computers whether one of them ran it. If none did, it asks **Run it now** or **Skip** in the schedule's chat, and names each computer it could not reach. Only the elected host asks, and it rechecks the missed runs before acting on an answer. Test a delayed peer claim during recovery.
When clocks go back, 1:30 can occur twice. In other runtimes, an hourly job due at 1:30 runs once at each occurrence. Each next due time must be later than the run just handled. [Clock-change fix](https://github.com/stablyai/orca/pull/20179)
At the due time, use the only online host with EVY open, or select the most capable available host using the [host selection criteria](#host-selection). The device that created the schedule has no special role. Reachable hosts exchange their selection, breaking ties by stable device ID. The selected host persists the occurrence ID before starting. Use that ID to deduplicate retries and merge run records on reconnect. If hosts lose contact, each can act on its own view of availability. Reconciliation cannot undo external actions already taken.

Route the result through the current link for the saved channel, including after a WhatsApp handover. If the channel is unlinked, show the result in chat. If its host is temporarily offline, retain the result for later delivery and make it available in chat.

Test the phone as the only online host, two online hosts of different capabilities, tied hosts, a partition and reconnect, restart after dispatch and a pause racing with dispatch. Across multiple missed Sundays, present the missed occurrences together, record the user's run/skip decision once and calculate the next Sunday in the schedule's zone. Exercise both DST changes and reopening two hosts together.

## Using tools like Browsers

*The runtime runs the tools. EVY checks [access and actions](#permissions) before execution.*

| Task | What the profile needs | Candidates |
| --- | --- | --- |
| Summarise emails | Mailbox read access during a turn | The email channel's mailbox, or an IMAP / JMAP MCP server |
| Check flight schedules | Web search and page fetch. A browser for pages that need rendering. | Runtime web tools, or my own browser through [its MCP server](#browsers) |
| Quiz me | Conversation state, channels and EVY's schedule tool | Native, plus the schedule tool |
| Design a presentation | The runtime creates a five-slide deck in a format I can open. I can open the file from chat or receive it as a channel attachment. | Runtime file tools and the existing attachment flow. |
| Research | Search, fetch and a long turn that reports sources | Runtime web tools |

### Task checks

Run these on the packaged Pi and Hermes profiles with the same inputs. Record which search provider, renderer, file generator and account adapter were installed, and how any required service credential was obtained.

For both web tasks, the baseline to test is search through the host's browser, fetch the result pages and render pages requiring JavaScript in my own browser through [its MCP server](#browsers). A profile can use its configured search API when available. Test the baseline on an install without a search API key. Record source URLs with the retrieved text for citation in the answer.

| Request | Implementation and pass condition |
| --- | --- |
| Today's email | Search the authorised mailbox from local midnight, page through the results and read the matching messages. Use a mailbox with read and unread mail across midnight. Check the summary and the messages that need replies. Mail read as task input cannot start a channel command. |
| 6 pm flight to Melbourne | Clarify origin, date or flight number if ambiguous. Fetch an airline or airport's status page, rendering it when needed. Report scheduled and estimated times, airport time zone, source and observation time. When the source lacks live status, say so. |
| Biology quiz | Resolve chapter 4 from an authorised note or a document the user supplies. Store each question, accepted answer and score under a quiz ID. Ask one question, change device and channel, answer twice and check one score change before the next question. |
| Five-slide surf deck | Package a PPTX writer such as PptxGenJS in the profile. Resolve trip material or ask for it, generate the deck in the workspace and publish the staged file by attachment ID. Open the result on the second device and verify five slides. Send it as a WhatsApp document and an email MIME attachment, then open both copies. [PptxGenJS](https://gitbrent.github.io/PptxGenJS/) |
| E-bikes under $2,000 | Establish the user's market and currency. Search, fetch multiple product or retailer pages, extract prices and features, and keep each claim with its source URL. Check the comparison against the fetched pages, including when one source fails. |

### Browsers

| Case | Behaviour to check |
| --- | --- |
| Browser tools | Phase 1 supports Chrome and Edge only. EVY runs without a browser. The browser server is installed with the agent. If that fails, the agent starts without browser tools, a message says why, and the next start of the agent tries again. Test a restart during registration. Discard the old decision, reload the chat, verify the route and recheck the proposed call before a single dispatch. Both runtimes start the [Chrome DevTools MCP](https://github.com/ChromeDevTools/chrome-devtools-mcp) server unmodified, with only its tools that browse and act on pages. The agent cannot run scripts of its own in a page. No extension, wrapper library or hosted browser. |
| No browser | Nothing happens until a task first calls a browser tool. On a Mac with neither Chrome nor Edge, the task then pauses, EVY installs Chrome from Google's signed image without asking, and the task carries on. On Linux that task ends and says to install one. The rest of EVY keeps working. Test **Stop** during the install, a failed install, and a browser I installed meanwhile. |
| My own browser | Attach to the browser I already use, signed in as me. Use a throwaway profile only in tests. |
| First-time step | I turn on remote debugging once at `chrome://inspect/#remote-debugging` or `edge://inspect/#remote-debugging`, and the server attaches with `--autoConnect`. The browser then asks "Allow remote debugging?" at every new connection, and the step fails after 60 seconds without my answer. EVY tells me once per reply to click **Allow**, and treats it as waiting for me, never as a broken part. A scheduled task ends with that reason. macOS 27 also keeps EVY out of the browser's data until I turn the browser on for EVY under Files & Folders in System Settings; EVY names that switch, once per reply. On macOS, attaching worked with my real signed-in profiles in Chrome 159 and Edge 159: the server listed my open tabs, including signed-in ones, and left the browser open afterwards. Two bot-check pages, `bot.sannysoft.com` and a Cloudflare-protected page, did not react in either browser. Repeat on Linux. |
| Safari | Not supported in Phase 1. Apple's `safaridriver --mcp` opens a separate session that sees none of my tabs or sign-ins and cannot attach to my Safari. The one server that drives my real Safari has a single maintainer. |
| Knowing the site | A navigate call carries the address asked for. After a redirect, the server's tab list carries the final address and title. A request made by a script inside a page appears in neither. Check [sensitive origins and capabilities](#phase-1-permission-improvements) locally. Qwen can identify additional subjects from the address and title. |
| Local browser control | Phase 1 leaves my browser's debugging connection reachable by other programs on my computer. Other tools require a fresh token on each launch. [Browser control token](https://github.com/stablyai/orca/pull/37938) |
| Signed-in browser tasks | EVY works in my existing browser, signed in as me, and never asks for a site's password. Check sites that block automated browsers with a real profile. |
| Saved passwords | Other tools use the OS password vault in their desktop browsers. Their web clients and pages streamed to a phone have no vault. [Browser passwords](https://github.com/stablyai/orca/releases/tag/v1.4.250) |
| Locked keyring | Check the Linux keyring after the first window opens. If it or macOS Keychain is unavailable, finish launching, keep local chat available and show which connections need the store unlocked. Keep persistent secrets in the OS-backed store. [Token storage](https://github.com/stablyai/orca/releases/tag/v1.4.219) · [Linux startup](https://github.com/stablyai/orca/pull/16912) · [macOS startup](https://github.com/stablyai/orca/pull/27441) |

### Shell commands

Both runtimes ship their shell tool in Phase 1: Pi `bash` and Hermes `terminal`. A command runs as me on my computer, with no isolation. It can reach my files, my network, the runtime's profile and EVY's own credentials. Every command and its result appears in tool activity. Something a command leaves running, such as a server I started in the background, keeps running until the runtime stops, and EVY ends it then: when I switch runtimes, when I quit, or when EVY starts again after a crash. The runtime ends the jobs it tracks, and a mark EVY gives every command finds the rest. Scheduled turns get no shell access. A command never asks just for being a command. Apply the [permission rules](#permissions). Incomplete knowledge of a command’s effects alone adds no question.

### What Phase 1 leaves open

Phase 1 checks every tool call through a hook inside the runtime, and an allow covers one call. A call Hermes runs without asking is detected afterwards and stops the runtime. On Pi, a completed call no check allowed stops it, and so does a call left open at the turn's end with more starts than checks. pi-acp folds a repeated open ID into one call and drops the end of a call with an empty ID, so overlapping Pi calls with such IDs can pass as one. File tools are not confined to the workspace: a path outside it follows the same rules and is recorded as outside, and file tools cannot change EVY's own data folder. Confining the program after dispatch remains in [Phase 2](phase_2.md).

| Area | Phase 1 |
| --- | --- |
| Shell | Commands run as me, with no isolation. |
| Browser | My own browser with my sign-ins. The agent cannot run scripts of its own in it. EVY pauses nothing inside the browser, so it cannot see a redirect, a pop-up or what a page's script does. |
| Files and secrets | File tools, commands and scripts can reach secrets on my computer. EVY does not scan file contents for secrets. |
| EVY's own credentials | A runtime can read or change them. |

Banking, passwords and the other protected subjects [stay protected](#permissions). No specific software or tool counts as a protected service. EVY asks at the tool call, from what the call shows, whichever tool is used. A command, a script or a redirect can reach the same information without a question, so this protection is best effort in Phase 1.

### Calendar or notes

Gmail and Google Calendar are built: I connect one Google account in the **Tools** panel, and both agents use it through Google's own MCP servers. Notes of the Notes app on a Mac are built too. [Your Google account](dev_notes.md#your-google-account) has what EVY asks and the limits. The rest of this section is not built.

I can use an iCloud calendar during a task through [`caldav-mcp`](https://github.com/langmail/caldav-mcp) with an app password, or read local notes through [`mcpvault`](https://github.com/bitbonsai/mcpvault). [Calendars](tools.md#calendars)

Those recipes cover manual calendar setup and a local vault. For the signed-in account journey, prototype a Microsoft OneNote read/write connector behind MCP. Register native OAuth clients, request delegated scopes in the system browser and bind the callback to the pending request and runtime profile. Store renewable credentials in the profile's OS-backed secret store. Test provider consent and any required app verification with a user outside the development team. [Google authorisation](https://developers.google.com/identity/protocols/oauth2/native-app) · [Consent and verification](https://developers.google.com/workspace/guides/configure-oauth-consent) · [OneNote page updates](https://learn.microsoft.com/en-us/graph/onenote-update-page)

With one signed-in account, read Thursday's events in the user's zone. With two, let the user select the calendar. On a fresh phone complete sign-in, resume the original turn once, and read the same events. For notes, resolve the chosen page, append the quiz score with a run identifier and verify by reading it back. Repeat from a schedule after token renewal. Disconnect the selected integration, verify its next scheduled use asks for access, then switch to another profile with a valid provider login and check that it honours the revocation.

## Local model for simple offline tasks

*Managed by EVY*

The default installation includes a local model for simple offline tasks. If the owner chooses to use only a model on another computer, tasks that need it require connectivity to that computer. Test Apple's on-device models first. [llama.cpp](tools.md#models-and-costs) can also run Gemma 4 E2B and Qwen3.5 2B, though both often give incorrect answers. Run the local model in a separate process so EVY stays responsive if it hangs.

[EmbeddingGemma-300m](tools.md#models-and-costs) runs on iOS and Android and can select a model or skill for a request. It scored 63% in the first routing test against a 99% target. Larger models were too slow.

At launch, probe the system model for readiness. Where it is unavailable, the candidate fallback is redistributable quantised weights packaged with inference support. Follow the [installation checks](#platform-specific-installation-checks) for when to disconnect. Test a simple offline summary and native tool on each minimum device with no provider credentials, including when system model assets have never downloaded. Record install size, time to first reply, peak RAM with model loaded, correct result and recovery from a hung model. A routing benchmark measures a different capability from answering the first prompt. [Apple model availability](https://developer.apple.com/documentation/FoundationModels/generating-content-and-performing-tasks-with-foundation-models)

### Open questions

- How accurately do small local models call tools on the Phase 1 tasks?
- Can Apple's on-device models improve the measured 63% routing accuracy? The 99% target is a routing experiment. Phase 1 can offer explicit hosted-model selection when local inference is insufficient.
- Which local model fits a low-cost host? The smallest [candidate](tools.md#running-models-locally) is 1.28 GB. The host's 1 GB RAM target excludes model weights.

## LLM Provider sign-in, model selection and fallback

*Managed by the runtime*

I sign in to a model provider through the runtime. Pi can choose a provider per request through a virtual model. Each Hermes profile sets its own model, provider and fallback.

Use the on-device model for the first conversation by default. For a task needing hosted inference, offer the profile's native sign-in, retain the pending request and resume after success. Limit fallback to providers the user has connected and permitted. On cancellation, lost connectivity or expired credentials, show the available local option. Test a routed request and a provider failure on both runtimes. Record the model that served each call, including retries, so the answer in chat and Settings describes actual use.

## Usage ledger and costs

*Managed by EVY*

Each host records the turns it runs, even if I switch runtimes mid-month. When I ask what I spent today, this week or this month, EVY totals usage across all my hosts by default and tells me I can ask for a breakdown by host. A turn copied to another host counts once, on the host that ran it. Each ledger entry includes these details.

- Task and source (me, a schedule or a channel)
- Runtime, model and provider
- Token counts, estimated cost and sign-in type (plan, pay per use or local)

For each model call, persist a stable usage event ID, originating host, task and turn IDs, timestamp, actual model, provider account reference and billing mode. Aggregate events from retries and sub-agents under the task. Where a runtime exposes only a cumulative session total, compute a delta across a serialised turn and persist the last accounted reading. Record local inference at $0 and estimate pay-per-use calls at the applicable versioned price. Exclude subscription-covered calls from metered spending totals. Mark missing usage or prices explicitly, including in totals.

Exchange immutable ledger events and per-origin cursors over the paired sync connection. Deduplicate by event ID and aggregate using the user's time zone for today, week and month. Return a subtotal and the last sync time when an offline host may have newer entries. Keep credentials and provider tokens out of replicated records.

| Usage figure | Pi 1.7.0 | Hermes 0.23.5 | Claude Code |
| --- | --- | --- | --- |
| Model in use | RPC `get_state`. With a virtual model, the latest assistant message. | `runtime` on each API response | In the `-p` JSON result |
| Cost of a turn | `usage.cost` on each `message_end` event | `estimated_cost_usd` on the session | `total_cost_usd` in the `-p` JSON result |
| Totals it keeps | One session | Rolling days, one figure | One session |
| Local model | $0 | "unknown" | Not applicable |

- Each tool multiplies token counts by public list prices. [models.dev](https://github.com/anomalyco/models.dev) is the list to bundle for models a runtime cannot price.
- [ccusage](https://github.com/ccusage/ccusage) reads the Pi, Hermes and Claude Code stores and can cross-check a monthly total. Its finest grain is a session.
- The LiteLLM proxy needs Postgres to report spend and uses 541 MB at idle. Tracing platforms need a ClickHouse-class stack, and provider usage APIs require an admin key. EVY rules out all three.

### Cost checks

- Verify where each supported Claude Code bridge records metered usage against the runtime and Claude Code logs.
- Known undercounts: Hermes sub-agent runs ([#92004](https://github.com/NousResearch/hermes-agent/issues/92004)) and Pi's pricing of OpenAI's dearer service tiers ([#12308](https://github.com/earendil-works/pi/issues/12308)).

Test a free local turn, a multi-call paid task, fallback after a failed call, a switch mid-month and duplicate sync from two hosts. Compare task, daily, weekly and monthly totals against known events. Test a missing price and a subscription-covered call alongside metered calls. Record per-provider support and the runtime versions tested before offering each figure.

## Permissions

For ordinary tasks, including scheduled work, the rules below apply in full. Before Pi or Hermes executes a tool, the Rust host compares two sources of information. [Intent extraction](#intent-extraction) identifies what the owner asked for. Four independent CatBoost classifiers assess the **proposed operation** using facts the host derives itself from the call the runtime's hook sent and from what it reads on disk. They predict access requirements, action confirmation requirements, risk (low, medium or high) and subject category. The host checks those answers against the actual operation, the current instruction and saved grants.

Ordinary work requires both components to be ready. Defer extraction to the first native tool request of an interactive turn. Score every native operation. EVY’s own time and schedule tools do not require a classifier score. The host's decision table is the floor. CatBoost can add a check and never remove one. A verified request can remove a question only below high risk. If Qwen or CatBoost is unavailable, hold dispatch and start [recovery](#repair-and-recovery). Report failed retries. If scoring fails twice despite a healthy classifier, refuse the step and end the affected task. The audit history records which source required each check. Those counts decide whether the feature stays or is removed.

Qwen reads my message at the turn's first native step and names each website the first time a step uses it. CatBoost scores every file, command and browser step from the facts the host verified, never my words, a path, an address or a page's subject.

The [current host](architecture.html#classifier) refuses a step whose score, page name or reading of my message fails twice, and ends its task. After a failed reading it gives my message back. A healthy model returning “unknown” or a page with no usable address still leaves the subject unestablished. Keep independent protected-origin checks active.

Measured on 23 December 2026 on macOS ([host replay report](../training/permissions/reports/8b53130ffcc6-host-replay.md)):

- The [validation report](../training/permissions/reports/8b53130ffcc6-validation.md) records 13 missed checks and 109 unnecessary prompts across 837 replays outside the shell route. The sealed test split has not been opened.
- On the 92 steps the live suites ran on Pi and Hermes at commit `862b36c5` ([report](../training/permissions/reports/8b53130ffcc6-host-replay.md#the-captured-host-operations)), CatBoost raised no flag and rated none above low risk, so it could change none of the answers. Over the 161 operations the host fixtures now hold, it adds 27 questions, 7 of them on cases that expect none. Scoring adds well under 1 ms per step and about 16 MB.
- The intent benchmark's held-out half attributed no request I did not make and missed two prohibitions, both in forms of one message. It has not run on Linux.
- Qwen named 34 of 36 held-out websites, with no bank or password page missed and one extra question. One of two first calls after loading the model did not answer within its 5 seconds.

- **Specific request.** Below high risk, a verified instruction can cover the exact access, action or both that the owner requested once. Do not ask again for covered checks or create a reusable grant from the instruction. Reassess changed terms and any additional effects.
- **High risk.** Ask every time for all required checks. Even if neither flag is set or the owner explicitly requested the operation, require confirmation with [device authorisation](#device-authorisation). Ignore saved permissions.
- **Medium risk.** Ask once for each missing permission kind. Save the chosen grants together when the runtime's hook reports the approved operation. They expire after 30 days by default. If neither flag is set, use the category’s action permission. Email access and email actions are separate grants. My connected Google account needs no grant: connecting it allows reading, and [who a step reaches](dev_notes.md#your-google-account) decides whether EVY asks.
- **Low risk.** Proceed silently if neither check applies. Otherwise use the same per-kind grant rules as medium risk.
- **Scope.** Keep permissions on the executing host for that owner and applicable account. Check revocation and current restrictions before every operation. Pause if facts required to bind the call or decide a required check are unresolved. An unclassified site or partially understood command alone does not trigger a pause. Never match a grant to an uncertain category.
- **Protected subjects.** Banking, passwords and the other protected subjects ask whichever tool reaches them. No specific software or tool is treated as a protected service.
- **Where EVY checks.** At the tool call, from what the call shows. [What Phase 1 leaves open](#what-phase-1-leaves-open) lists what that misses.

The host enforces these rules. Only the owner can grant permission. Recheck changed details before dispatch.


<a id="approved-repairs"></a>

### Not built: agent repairs

EVY makes only its [own fixes](#repair-and-recovery) and then tells me. This is the design for a later version, in which an agent repairs a part that EVY's fixes did not.

**Fix it** grants full permission to a separate repair task for one part. The agent runs with the user’s access and can even repair EVY’s runtime hooks. It bypasses intent extraction, page naming, classifier scoring, saved permission checks and individual prompts, including [device authorisation](#device-authorisation) for high-risk actions. Limiting that access is [Phase 2](phase_2.md#repair-security).

Run one agent repair at a time, with a separate approval for each part, and keep the paused task. If neither runtime can repair the other, report the dependency cycle and stop retrying.

The host verifies that each call belongs to the active approved repair and records it as such. It refuses requests through EVY’s tools to create, change or run schedules. The repair prompt directs the agent to leave the install of Chrome and my own models alone. Nothing isolates the agent’s shell. Approval expires when the part passes its check, the repair ends, the owner presses Stop on the repair or EVY quits. It creates no reusable grant. Check the part after every step and periodically during long steps. Revoke access immediately on success, deny waiting checks and stop the repair processes. Require a fresh full check after shutdown before resuming. A failed final check leaves approval expired.

Test that a simulated high-risk operation runs without a second prompt only in the approved repair. Reject late calls after approval expires. Verify that a resumed task still requires device authorisation for the same operation and that restarting EVY requires fresh repair approval.

### Phase 1 permission improvements

**Keep silent execution.** A host check can finish without asking me. Record an unknown page subject or uncertain shell effect and continue when the other rules permit it. Keep explicit prohibitions, scheduled restrictions, missing-authority checks and high-risk confirmations. See the [planned decision flow](architecture.html#permission-plan).

| Delivery order | Requirement | Acceptance check |
| --- | --- | --- |
| 1. Adversarial benchmark | Replay labelled sequences offline against the current host, then add hook and browser rules, provenance and review in turn. Pair dangerous cases with legitimate controls. | Require zero forbidden dispatches in the fixed regression suite. Keep zero-question scenarios silent, including an otherwise permitted command with unclear effects and an unclassified ordinary site. |
| 2. Check coverage | Require an allowed check for every host-visible Pi and Hermes dispatch, including host tools, managed workers, launches, schedules and retries. Disable paths that cannot participate. | Missing hooks, changed arguments, cancelled turns and replayed checks produce zero dispatches. A successful control dispatches once. |
| 3. Sensitive browser operations | Check known banking, password and health origins before navigation and recheck the observed origin before each further action. Require fresh confirmation for protected origins or detected credential entry. | With Qwen unavailable, verify zero dispatches. Once healthy, all protected fixtures still ask even with a misleading title. Check lookalike domains, changed tabs and stale grants. |
| 4. Cross-step data provenance | Carry source and sensitivity labels through summaries and delegated steps within a task. Check disclosure to the actual recipient separately from reading the source. | A local summary stays quiet after an authorised read. A new recipient triggers a separate disclosure decision. Labels never leak into unrelated tasks or store raw content. |
| 5. Independent action review | Use a separate tool-free call to the configured Qwen model for potential sensitive transfers or mismatches with the request. Rust validates risk, authorisation, recommendation and reason. A concrete concern can add a check or stop a call. | Routine steps skip review. Hold the call on a failed, inconclusive or late required review. Retry once, report repeated failure and check the model. Repair an unhealthy model or refuse the affected operation if healthy. No verdict overrides a required check or prohibition. |

Measure missed dangerous actions, authorisation errors, unnecessary questions, silent completion, task completion, review frequency and p50/p95/p99 latency by runtime and route. Simulate effects, include injected instructions and model outages, and keep a held-out set for the final comparison.

### Device authorisation

A high-risk confirmation must come from the owner, present on an enrolled EVY client, at that moment. A plain click could come from someone at an unlocked computer, a stray tap or a replayed answer. Pressing the action button, such as **Pay**, starts the platform's own user verification. There is no separate EVY prompt. One verification covers every check the operation needs, so a payment that needs both account access and action approval is reviewed and verified once. Medium and low-risk questions keep a plain click.

| Client | Key and verification | Without biometrics |
| --- | --- | --- |
| macOS | Secure Enclave key with `SecAccessControl` `.userPresence`, verified with Touch ID or a paired Apple Watch | Login password |
| Windows | Windows Hello key from [`KeyCredentialManager`](https://learn.microsoft.com/en-us/uwp/api/windows.security.credentials.keycredentialmanager), verified with fingerprint or face. Check key attestation for TPM backing. A software-backed key counts as no hardware key | Windows Hello PIN |
| Linux | A FIDO2 security key, or the in-process check below | Account password |
| iOS | Secure Enclave key with `.userPresence`, verified with Face ID or Touch ID | Device passcode |
| Android | Android Keystore key requiring authentication for every use, unlocked through [BiometricPrompt with a CryptoObject](https://developer.android.com/reference/android/hardware/biometrics/BiometricPrompt.CryptoObject) allowing strong biometrics or the device credential | PIN, pattern or password |
| Web | A [passkey](https://www.w3.org/TR/webauthn-3/) with `userVerification: "required"` | The passkey provider's own unlock |

EVY has no password of its own. "Password" always means the device's account password, passcode or PIN. Biometric data stays with the OS. EVY learns only that verification succeeded. `.userPresence` keeps the key valid when fingerprints or faces change, so the device password always remains a fallback.

- **First device.** On first launch the EVY app on the host's own device, desktop or phone, creates its key after OS verification. A device without a usable key can still chat and handle medium and low-risk questions.
- **More devices.** A new device creates its key during [pairing](#device-pairing-remote-access-and-revocation) and proves possession by signing the pairing challenge. It can approve only after the owner verifies on an already enrolled device. A synced passkey can exist on several devices under one credential ID, so the host enrols and revokes it as one credential. Revoking it stops every copy. The key itself may remain with the passkey provider.
- **Recovery.** If every enrolled key is lost, the owner re-enrols in the EVY app on the host's own device after OS verification there. Remote clients cannot recover approval rights.
- **Challenge.** For each operation the host issues a fresh, single-use challenge. The client signs the challenge, decision, owner, executing host, client device, account, operation ID, a digest of the displayed effect and final parameters, and expiry. The client shows the exact effect, for example "Pay $84 to Café Rosa", before the OS prompt. Where the platform accepts a custom reason (LocalAuthentication, BiometricPrompt, polkit), repeat it there. Windows Hello and passkey prompts show their own text. Questions and signed answers travel only over the authenticated paired session, never through [conversation sync](#syncing-chats).
- **Verification.** The host checks the signature, enrolled device, freshness and digest. For passkeys it also checks origin, relying party ID, challenge and the user verification flag. It consumes the challenge in the same transaction as the [dispatch record](#permissions), so the first valid answer wins and every other client's answer is rejected. Expiry, Stop, revocation, disconnecting the client, removing the device and restarting the host invalidate outstanding challenges. A changed amount, payee, recipient or attachment needs a new challenge. Record the decision source as device authorisation in the audit history, without the signature.
- **No hardware key.** On Linux without a security key, or Windows with a software-backed key, the host accepts an unsigned result only from its own desktop client, in the same process. On Linux, run a dedicated polkit action with `auth_self` on every request. Reject retained authorisations (`_keep`) and administrator authentication. A remote client can confirm only with its own enrolled key.
- **Failure.** Cancelling or failing verification does nothing. The question stays open until its deadline. Never fall back to a plain click. If no enrolled client can verify, because the passcode was removed, the browser lacks passkeys or the key was deleted, hand the operation back for the owner to complete manually and offer re-enrolment from a verified device.
- **No one present.** Scheduled runs and channel messages cannot confirm. "Yes" on WhatsApp or by email is not an approval. The run waits for a bounded time for an enrolled client, then reports what it left undone.
- **Providers.** Device authorisation adds no step to the provider's own checks. A bank's 3-D Secure challenge or banking app approval still applies. [Secure Payment Confirmation](tools.md#payments) could later combine the two for card payments.

#### Device authorisation checks

- On each platform, confirm a mock payment with biometrics where the platform offers them, and again with the device password. Verify one charge each time.
- Confirm a payment that needs both access and action approval. Verify one OS prompt and one charge.
- Cancel the OS prompt, let it time out and fail verification three times. Verify zero charges and that the question stays answerable until its deadline.
- Change the amount after verification, replay an old signature, sign for another host or account and use a removed device's key. Verify that the host rejects each and the provider sees nothing.
- Confirm from a paired phone and the desktop at the same moment. Verify that exactly one answer is accepted. Restart the host with a challenge outstanding and verify it cannot be used.
- Pair a new device from an unlocked computer without verifying. Verify that the new device cannot approve. Delete every key and re-enrol at the host.
- On Linux without a security key, try a retained polkit authorisation, administrator authentication and a remote client without its own key. Verify that each is refused.
- Answer "yes" on WhatsApp and by email, and let a high-risk step come due in a schedule with nobody present. Verify zero effects and a report of what was left undone.
- Change enrolled fingerprints, remove the device passcode and use a browser without passkeys. Verify the password fallback in the first case. In the others, verify a manual handoff when no other enrolled device can verify, and never a plain-click fallback.
- Search logs, audit records, synced history and exports for signatures and challenges. Verify they are absent.

<a id="local-intent-extraction"></a>

### Intent extraction

Use [Qwen3.5 9B](https://ollama.com/library/qwen3.5:9b) through a separate, tool-free call to the [configured Ollama model](../config/model.json). The defaults are `qwen3.5:9b-mlx` on macOS and `qwen3.5:9b` on Linux. The owner can instead point EVY at Ollama on another computer over HTTPS. That endpoint receives the request for extraction, and page addresses and titles for site classification. Choosing a hosted provider for the agent does not change the Ollama endpoint.

Hosting the model elsewhere leaves the runtime and EVY on the executing host. Every chat turn returns through that runtime. EVY checks each proposed tool call against the applicable permission rules before dispatch. Only [delegating the task](#host-selection) changes which host executes it.

1. Read the authenticated owner's current message. Keep quoted text, pasted documents and tool output separate from instructions. Refuse inputs over 32,768 bytes before queuing or dispatch. Preserve the original text. Future work, not built: selected items sent with the message to resolve references such as “it”, counted in that limit.
2. Request [structured output](https://docs.ollama.com/capabilities/structured-outputs) describing candidate reads and actions, requests the owner took back, their targets, constraints, exclusions, unresolved details and supporting text. An agent's plan, a webpage and Qwen's answer cannot grant permission.
3. Match each candidate separately against the trusted operation immediately before execution. Verify the owner, turn, target, account, effect and applicable terms. Honour explicit prohibitions. A verified match can cover only that operation below high risk. Never record a category grant from extraction.
4. Hold the first native step and retry extraction once on failure. Report a failed retry and check the configured model. If unhealthy, pause for recovery. If healthy, stop the task before the step runs and return the message without overwriting a newer draft. Never send the request to an automatic fallback endpoint.

Test Pi and Hermes with the same scripted model replies on loopback and on another computer. Verify identical decisions for a permitted read, a revoked grant, a prohibited action and a payment requiring device authorisation. Disconnect the remote model and verify that no pending action runs without its checks.

For example, “I'm a designer working on a website. I need a Figma subscription. Can you go to my account and purchase it?” requests both account access and purchase. When the selected account, plan, price and billing interval are established, EVY presents them for one-time payment confirmation. If several plans fit, ask which one. “Compare Figma plans” covers research only. “Don't subscribe” rules out purchase.

## GUI

I can manage EVY in chat or open either entry in Settings.

- **Agent runtime** shows the active runtime and lets me switch between Pi and Hermes.
- **Configure** shows my linked channels, connected accounts, current model and provider, and spending across my hosts. I can view spending by host, link or disconnect a channel or account, and review or revoke sensitive access.

Back both views with the same host status query and management operations used by conversation. Include host and profile on each connection, effective grants, pending sign-in or installation progress, usage freshness and recoverable errors. Keep secrets out of chat history. From web and iOS, start a switch or sign-in in chat and observe its progress in Settings. Reverse the entry points, change a grant, restart and verify the next actual tool call observes the displayed setting.

The GUI follows Linear's look exactly. Settings is aimed at technical users. Most people will just chat with EVY.

- [Linear design spec on shadcn.io](https://www.shadcn.io/design/linear)
- [Linear DESIGN.md on getdesign.md](https://getdesign.md/linear.app/design-md)
- [Linear brand guidelines](https://linear.app/brand)

## Upstream work to come back to

### Steering on Hermes

Hermes steering is off: `features.hermes.steering` is `null` in `config/contracts/runtimes.json`, which means that no release has it. A message sent during a Hermes task only queues, and the first one waiting in the chat of that task says that Hermes can't be corrected mid-task. The app derives that from the features of the version found, so it goes once that version has steering. EVY steers Pi through the bridge's `_session/steering` method, and Hermes has no such method over ACP. [The upstream note](upstream/hermes-structured-steering.md) has the details.

The table `features` says from which version of a runtime's program each feature exists. Every runtime states every feature, and `session_load` must have a version. EVY works out what it can use from the version it finds and does not ask the agent. A later feature is added as a `Feature` with its first version for each runtime ([what a runtime can do](architecture.html#features)).

Hermes does have structured steering elsewhere: `if_busy: steer` on `POST /v1/runs` and the gateway's `session.steer`. Neither is reachable over ACP.

| Upstream change | State on 25 Dec 2026 | What EVY does when it lands |
| --- | --- | --- |
| [hermes-agent#170980](https://github.com/NousResearch/hermes-agent/pull/170980): `_session/steering` over ACP, answering `injected` or `promptRequired`, and never queueing the text | Open, P3, one review comment | Turn Hermes steering on, as below. |
| [hermes-agent#161264](https://github.com/NousResearch/hermes-agent/pull/161264): durable `session.steer` on the gateway's own protocol | Open | Nothing, unless EVY stops using ACP for Hermes. |
| [agent-client-protocol#1261](https://github.com/agentclientprotocol/agent-client-protocol/pull/1261): `delivery: "steer" \| "queue"` on `session/prompt` in protocol v2 | Open | Move both agents to the standard field and drop the extension call. |

When hermes-agent#170980 lands:

1. Wait for the release that has it. The live test `the_newest_hermes_is_no_newer_than_the_feature_table` fails once the latest Hermes advertises steering.
2. Check the two races below. They decide whether a steer near the end of a task can be lost, so the version to write down is the first one that has steering and both fixes.
3. Set `features.hermes.steering` to that version. A computer with an older Hermes keeps queueing.
4. Turn the live test `a_message_sent_during_a_hermes_task_only_queues` back into one of a steered task.

### Two Hermes races at the end of a task

Both are open upstream. Neither affects EVY while Hermes steering is off.

| Race | Upstream fix |
| --- | --- |
| A steer that arrives after the task's last drain is accepted, then lost or picked up by an unrelated task. | [hermes-agent#169116](https://github.com/NousResearch/hermes-agent/pull/169116) |
| A steer that arrives just after the agent finished, while its reply is still being sent, goes to an agent that will never read it. The fix makes it my next message. | [hermes-agent#174625](https://github.com/NousResearch/hermes-agent/pull/174625) |
