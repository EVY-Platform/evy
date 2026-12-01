[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](#pi-and-hermes)

# Phase 1: Personal intelligence

See [Completion criteria](roadmap.md#phase-1-personal-intelligence) in the roadmap.

## User experience

The flows below assume EVY runs on the user's own computer, where it can use the browser and apps they are already signed in to. A flow that differs on a new device or phone will be listed under each scenario.

### Install and first conversation

1. The user installs EVY with one click, from an app store on a phone, mac or windows, or an installer on a computer. There is no account to create, no terminal and no runtime to choose.
2. On first launch EVY starts the bundled Pi runtime with its starter profile. That device becomes a host. The user can start chatting.
3. The user types a request in the EVY client and sees the reply stream in, including the tools EVY used.

### Pair another device

The user installs EVY on a second device with the process above:

| | Same Wi-Fi | Over the internet |
| --- | --- | --- |
| Trigger | EVY notices another EVY instance on the network, or the user mentions "my computer is already connected". | The user mentions "my computer is already connected". |
| Ask | EVY asks whether they want to pair so both devices keep the same conversations. | Same. |
| If the user says no | EVY stops and remembers not to ask again. | EVY stops. |
| If the user says yes | A "Pair with new device" notification pops up on the first device. Tapping it shows a QR code. | EVY prompts the user to open the first device and ask for pairing, after which the first device then shows a QR code. |

Once paired, on Wi-Fi or over the internet:

1. The second device shows the same conversations.
2. A conversation started on the computer can be continued on the phone, and the other way round.
3. The user can revoke a device by asking for it.

### Link channels

The user says "I want to message you on WhatsApp", or email, or asks for a task that requires access to WhatsApp or Email. EVY finds the WhatsApp and email accounts the user is already signed in to in their browser or app, and links them, without asking for an account or address if it can.

Once linked:

1. EVY sends a first message on the new channel, so the user knows where to find it.
2. The user can message EVY on either channel, with the EVY client closed.
3. Only the linked sender is answered. Unknown senders and group chats follow the profile's access rules and never see private history.
4. The user unlinks a channel by asking for it. The other keeps working.

On a new device or phone, or sometimes on the computer, EVY has no signed-in accounts to find. It shows a code to scan, or a button to tap when WhatsApp is on the same phone, and asks for the email address, and a password if needed.

### Get tasks done

| The user asks | What happens |
| --- | --- |
| "Summarise the emails I got today." | EVY reads the mailbox and replies with a short summary and the messages that need an answer. |
| "Is the 6pm flight to Melbourne on time?" | It looks up the schedule on the web and replies with times and the source. |
| "Quiz me on chapter 4 for my biology test." | It asks one question at a time, marks each answer and keeps the score across devices and channels. |
| "Make a five-slide presentation about our surf trip." | It produces a presentation the user can open or receive as an attachment. |
| "Research the best e-bikes under $2,000." | It searches, reads several sources and replies with a comparison and links. |

### Schedule recurring tasks

1. The user says "Quiz me every Sunday at 9am on my biology class."
2. Each Sunday the quiz arrives, even when no EVY client is open, as long as a host is on.
3. The user lists, pauses or removes schedules by asking: "what have you got scheduled?", "pause the Sunday quiz", "stop the Sunday quiz".
4. If all hosts were off at 9am, the 1st host that comes online sends a message to the user asking if they still want the quiz.

### Use a calendar or notes account

1. The user asks for something that needs the account, like "What's on Thursday?", or says "connect my calendar".
2. EVY finds the calendar or notes account the user is already signed in to in their browser and answers.
3. From then on tasks use the account, including scheduled tasks. "Add my quiz score to my study notes" writes to the notes account.
4. The user disconnects an account by asking for it.

On a new device or phone, EVY opens the service's sign-in first. The user signs in once, with nothing to copy or paste, and EVY picks the request back up.

### Switch runtime

1. The user says "I heard about this cool Hermes agent I could use, can you switch?", in the EVY client or on a linked channel.
2. Pi keeps answering while Hermes downloads and sets up. Progress shows in the conversation.
3. EVY opens Hermes sign-in if needed, then switches. New requests go to Hermes, and Hermes starts again after a restart.
4. Schedules, history, tool approvals and account links stay with the runtime that created them. "Switch back to Pi" brings them back.

### See provider and costs

1. The user asks "which model are you using?" or "what have I spent this month?"
2. EVY replies with the selected provider and what the runtime or provider reports as spent.

### GUI

Everything above happens in conversation. **Settings** is a small fallback with two entries: Agent runtime, and **Configure**, which opens the active runtime's own setup. It helps when the user

- wants to check at a glance what is set up: the active runtime, linked channels, connected accounts, the selected provider and reported spend.
- wants to change detailed runtime settings, such as tools, approval settings and MCP connections.
- prefers tapping to typing for a one-off change, like switching to Hermes or signing in to a calendar.

## Technical capabilities

| # | Capability | Needed for | Provided by |
| --- | --- | --- | --- |
| 1 | Packaged installer with Pi bundled, per platform | One-click install | EVY |
| 2 | Process supervisor that starts the saved runtime on launch and boot, health-checks it and restarts it | Every criterion | EVY host |
| 3 | Background service that keeps the runtime and its consumers alive with the client closed | Channels, schedules | EVY host |
| 4 | Device pairing, remote reachability and revocation | Pair another device | EVY |
| 5 | Session view in each client that sends requests to the host and streams the runtime's replies, tool activity, files and approval prompts | Tasks across devices | EVY client over the runtime's native interface |
| 6 | Channel consumers for WhatsApp and email with sender linking, access rules and duplicate handling | Link two channels | Runtime plugins |
| 7 | Scheduler with a delivery channel, missed-run policy and run history | Recurring tasks | Runtime or plugin |
| 8 | Tools for web search, page fetch, browsing, files and document output | Tasks | Runtime tools and extensions |
| 9 | MCP connections to a calendar or notes account, with sign-in | Calendar or notes in a task | Runtime MCP support |
| 10 | Model provider sign-in, model selection, fallback and an optional local model | Complex tasks | Runtime |
| 11 | Provider and cost reporting | See provider and costs | Runtime or provider integration |
| 12 | Tool permissions and approvals | All tool use | Runtime |
| 13 | Conversations and memory that persist across restarts and devices | Tasks across devices | Runtime |
| 14 | Setup steps opened from the conversation (channel linking, account and provider sign-in), with **Configure** in Settings as the fallback into the active runtime's native setup | Channels, accounts, providers | EVY |
| 15 | Runtime selection: saved choice, setup recipes, Hermes download and a switch sequence with rollback | Switch runtime | EVY host |

EVY builds rows 1 to 5, 14 and 15. The runtime and its plugins supply the rest through their own features. EVY does not wrap them in a shared interface.

```mermaid
flowchart LR
    phone["EVY client<br/>paired device"] -->|"pairing link"| host
    subgraph device["Host device"]
        host["EVY host<br/>supervisor · pairing · runtime selection"] --> runtime["Active runtime<br/>Pi or Hermes"]
    end
    runtime --> channels["WhatsApp · email"]
    runtime --> accounts["MCP servers<br/>calendar · notes"]
    runtime --> models["Local model · model provider"]
```

## Pi and Hermes

EVY ships with Pi and starts it on first launch. Hermes is the second runtime, downloaded when a user first selects it. Only one profile is active at a time.

| | Pi | Hermes |
| --- | --- | --- |
| Role | Bundled default | Optional, downloaded on first switch |
| Why | MIT licence, which can ship inside GPL-3.0-only EVY. TypeScript SDK and RPC mode match EVY's stack. Small core, with scheduling and channels added as extensions. | MIT licence. Scheduling, the messaging gateway and profiles are built in, so fewer plugins need pinning. |
| Main risk | The scheduler and channels are third-party extensions. Extensions run with host privileges. The scheduler only runs while a Pi session is open. | Larger install. In-process plugins need containment. An interrupted turn can need explicit resolution after a restart. |

Both scored highest among the candidates reviewed in earlier desk research. Neither has been benchmarked on EVY's target devices.

### Starter profiles

Each runtime ships with a starter profile that covers the completion criteria using native features and plugins.

| Capability | Pi | Hermes |
| --- | --- | --- |
| Recurring work | Trial the session-based scheduler in a supervised Pi process. It checks due jobs at startup and while the session is open. Verify missed-run behaviour and project storage. [pi-schedule](https://pi.dev/packages/pi-schedule) | Use cron in the profile's running gateway. Schedule a quiz with a delivery channel and inspect its run history. [Hermes scheduled tasks](https://hermes-agent.nousresearch.com/docs/user-guide/features/cron) |
| Channels | Trial WhatsApp for inbound chat and an email channel extension for replies. Verify that the linked sender can continue the same quiz after restart. [WhatsApp-Pi](https://pi.dev/packages/whatsapp-pi) · [Pi channel extensions](https://pi.dev/packages/@ai-outfitter/channels) | Configure WhatsApp and email in the messaging gateway. Check sender pairing and cross-channel replies. [Hermes messaging](https://hermes-agent.nousresearch.com/docs/user-guide/messaging) |
| Model routing | Select providers in Pi. A virtual model can choose the underlying model per request. [Pi virtual models](https://docs.pi.dev/latest/virtual-models) | Configure the profile's model, provider and fallback, with a job-specific model where needed. [Hermes models](https://hermes-agent.nousresearch.com/docs/user-guide/configuring-models) · [Cron model selection](https://hermes-agent.nousresearch.com/docs/user-guide/features/cron) |
| Tools, approvals and accounts | Load extensions and connect an MCP server in Pi. Use Pi's tool settings and any approval extension chosen for the profile. [Pi extensions](https://docs.pi.dev/latest/extensions) · [Pi MCP](https://docs.pi.dev/latest/mcp) | Enable built-in toolsets, plugins and MCP servers in the Hermes profile. Configure its native approvals and sign in to each service there. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |
| Conversations and memory | Pi owns sessions. Trial a Pi memory extension if recall across conversations is needed. [Pi documentation](https://docs.pi.dev/) | The profile holds conversations, memories and gateway state. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

When a capability is missing, try another runtime plugin or MCP integration and document the gap in that profile.

## Host and installation

The host is a small supervisor around the runtime. It starts the saved runtime on launch and boot, checks its native interface responds, restarts it after a crash and stops it cleanly. It also runs pairing and the runtime switch.

- **Computer.** One installer contains EVY, Pi and the pinned starter-profile plugins. It registers a background service so schedules and channels work with the window closed.
- **Phone.** A phone is always a client. Whether it can also be a host is open. No runtime has verified unattended execution on iOS or across Android sleep, and app store rules limit downloading executables such as Hermes. A phone that cannot host needs a paired computer or home device.
- **Resource targets.** 512 MB RAM and 0.5 CPU for the profile with native tools or a remote browser. 1 GB and 1 CPU with a local browser. Model weights are measured separately.

Needs investigation

- Packaging per platform, code signing and whether GPL-3.0-only EVY can ship through each app store.
- Which phones can host an unattended runtime, and what a phone-first user sees before they pair a host.
- Whether a fresh install can answer before provider sign-in, using a downloaded local model.

## Pairing and remote access

A client must reach a host on the same Wi-Fi and from outside the home network, with no account and no router setup.

- **Start with** [Iroh](tools.md#pairing-and-remote-access). The host shows a QR code containing its public key. The phone dials that key, connects directly where it can and falls back to a relay.
- **Same Wi-Fi.** mDNS / DNS-SD finds the host without the relay. iOS asks for local network permission.
- **Revocation.** The host keeps the list of paired device keys. Removing a key blocks that device on its next connection.
- **Session view.** Each client talks to the active runtime's native interface through the host. Pi offers RPC mode. Hermes offers a local runs API with streaming, approval and cancellation. Sessions live in the runtime, so every paired device sees the same conversations.

Needs investigation

- Direct-connection rate on mobile networks, and whether EVY must run its own relay. Iroh's public relays are rate-limited with no uptime guarantee.
- How the client renders two different native interfaces: a thin client per runtime, or the runtime's own web view.
- Compare WireGuard with Headscale against Iroh.

## Channels and schedules

A scheduler or channel needs a running consumer that can wake the agent. An MCP server that lets the agent read a mailbox during a turn only covers the read. Test incoming delivery with the EVY client closed.

- **Pi's scheduler is session-based.** It only fires while a Pi session is open, so each host keeps a supervised Pi process running. A run that came due while all hosts were off follows the plugin's missed-run policy.
- **Hermes runs cron and channels in its gateway.** The host keeps the gateway running for the `evy` profile.
- **Sender linking.** Each channel links one sender to the user. A reply is matched to the linked user and task before EVY acts. Email adds the mail provider's DMARC result as a check on the sender's domain.
- **Duplicates.** A resent reply must advance the quiz once. This depends on each channel plugin's handling of message IDs.
- **Cross-channel.** A quiz asked on WhatsApp and answered by email needs both channels to resolve to the same conversation.

Needs investigation

- How each WhatsApp integration connects, and whether WhatsApp's terms allow it for a personal assistant.
- Whether Pi's two channel extensions share one conversation, or need a different plugin.
- Each runtime's missed-run policy, and whether schedules survive a host restart.
- Telegram and Web Push as alternatives. See [Messaging](tools.md#messaging).

## Tools and connected accounts

| Task | What the profile needs | Candidates |
| --- | --- | --- |
| Summarise emails | Mailbox read access during a turn | The email channel's mailbox, or an IMAP / JMAP MCP server |
| Check flight schedules | Web search and page fetch. A browser for pages that need rendering. | Runtime web tools, [Playwright](https://playwright.dev/) locally, [Browserless](https://github.com/browserless/browserless) remotely |
| Quiz the user | Conversation state, scheduler, channels | Native |
| Design a presentation | File writing, a slide format the user can open, delivery to the client or as a channel attachment | Runtime file tools. Format to be chosen. |
| Research | Search, fetch and a long turn that reports sources | Runtime web tools |
| Calendar or notes | MCP server with account sign-in | CalDAV for calendars. Notes server to be chosen. See [Calendars](tools.md#calendars). |

Users change tools, approval settings and MCP connections through **Configure**. Secrets are entered through the runtime's or provider's sign-in flow and stay in that runtime's storage. A calendar connected to both profiles is signed in twice.

Permissions use each runtime's native approvals. A shared EVY permission layer is deferred. See [Optional agent permissions](optional_permissions.md).

Needs investigation

- How a runtime on the user's computer uses the browser and apps they are already signed in to for WhatsApp, email, calendar and notes, and which operating system permissions that needs.
- Which calendar and notes MCP servers to pin, and whether each signs in without the user copying keys.
- How a generated file reaches a paired phone.
- Whether a local browser fits the 1 GB target, or the starter profile uses a remote one.
- Which approval settings give the fewest prompts while still asking before a send or a purchase.

## Models, providers and costs

- **Providers.** The user signs in to a model provider through the runtime. Pi can route per request with a virtual model. Hermes sets a model, provider and fallback per profile, and a model per scheduled job.
- **Local model.** Optional in Phase 1. A simple task can run offline on a local model served by [llama.cpp](tools.md#models-and-costs) where the device has the memory. Gemma 4 E2B and Qwen3.5 2B are the first models to test.
- **Costs.** EVY surfaces what the runtime or its provider integration reports. [LiteLLM](tools.md#models-and-costs) is an optional gateway if a runtime's own reporting falls short.

Needs investigation

- What each runtime reports: per request, per session or per job, and whether scheduled runs are included.
- Fallback behaviour when the provider is disconnected.
- Tool-call accuracy of small local models on the Phase 1 tasks.

## Switching runtimes

EVY ships with Pi and starts it on first launch. Users switch to Hermes by asking for it, in an EVY client or on a linked channel, or in **Settings** → Agent runtime. EVY then downloads, installs and configures Hermes with the proper settings. The host only acts on a request made by the user. Content the runtime reads during a task cannot trigger a switch.

### What EVY saves

EVY remembers one choice per host. After a user selects Hermes, the entire runtime preference is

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

EVY applies a recipe on first setup. Returning to a configured profile reuses the user's settings.

### Native configuration

| Choice | Native configuration | What **Configure** opens |
| --- | --- | --- |
| Pi | A dedicated Pi agent directory selected with `PI_CODING_AGENT_DIR` and a dedicated working directory for project-scoped extensions. | Pi's configuration and package commands in that environment. The profile supplies its scheduler, channels, model selection and MCP connections. [Pi environment](https://docs.pi.dev/latest/environment-variables) · [Pi extensions](https://docs.pi.dev/latest/extensions) |
| Hermes | A named Hermes profile such as `evy`. Target it explicitly with `hermes -p evy` when opening setup or operating the gateway. | The profile's native setup (`hermes -p evy setup`), model settings and messaging configuration. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

Users change providers, tools, approval settings and MCP connections through **Configure**. The runtime and its plugins read those settings directly. Users enter secrets through the runtime's or provider's sign-in flow.

### Switch sequence

```mermaid
flowchart TD
    request["Switch requested by the user"] --> same{"Target already active?"}
    same -- yes --> no_op["Do nothing"]
    same -- no --> prepare["1. Prepare the target while the current runtime keeps serving"]
    prepare -- fails --> keep["Current profile stays active"]
    prepare --> drain["2. Drain the current runtime, pause its triggers and consumers"]
    drain -- "shutdown unconfirmed" --> attention["Show which runtime needs attention, keep the other one's consumers stopped"]
    drain --> start["3. Start the target, check its native interface responds"]
    start -- fails --> restore["Stop the target, restore the previous selection and its services"]
    start --> commit["4. Save the selection, enable the target's session view, triggers and channels"]
```

| Step | What the host does |
| --- | --- |
| 1. Prepare | On the first switch to Hermes, download and install the pinned Hermes release and required plugins, then apply the Hermes starter configuration. On later switches, reuse the installation and native profile. Show download and setup progress and open native sign-in if needed. Keep the target's triggers and listeners disabled during setup. |
| 2. Drain | Let an active turn finish, or let the user cancel it through the current runtime. Stop accepting new inputs in that profile. Pause its scheduled triggers and channel consumers, including external timers its plugins installed. Verify they have stopped before enabling the target. |
| 3. Start | Start the target and check that its native interface responds. |
| 4. Commit | Save the active selection atomically. Expose the target's session view and enable its configured triggers and channels. New requests go to this profile. |

The host serializes switches, so two paired devices cannot activate different profiles at once. A profile whose background work cannot be paused independently needs a different plugin for the MVP recipe.

| Failure | Result |
| --- | --- |
| Preparation fails | The current profile stays active. |
| A later step fails | The host stops the target and restores the previous selection and its services. |
| The switch is interrupted | The host reconciles running services with the saved selection before enabling delivery. |
| The host cannot confirm shutdown | EVY shows which runtime needs attention and keeps the other one's consumers stopped. |

### What stays behind

| Item | After a switch |
| --- | --- |
| A Sunday quiz created in Pi | Stays in Pi. To move it, recreate it in Hermes and retire the Pi original first. Otherwise both copies end up enabled as the user switches back and forth. |
| A Sunday missed while Hermes was active | Pi's scheduler decides what to do when the user returns. |
| Sessions, memory, tool grants and account links | Follow each runtime's own storage rules. |
| A calendar connected to both profiles | Both runtimes see the same remote events through MCP. The shared calendar does not transfer a conversation or give the other runtime account access. |

### Acceptance checks

| Scenario | Do | Verify |
| --- | --- | --- |
| Fresh install | Launch EVY. | Pi starts with its starter profile and can use a native tool. EVY displays no runtime chooser and makes no Hermes download request. |
| First switch | On a fresh install, say "Switch to Hermes" in the EVY client. Then restart EVY. | EVY downloads Hermes, applies its configuration and serves the next request with Hermes, with no confirmation step. Hermes starts again after the restart. |
| Channel request | Say "Switch to Hermes" on a linked channel. | Same result as First switch. |
| Request from someone else | Have an unknown sender say "Switch to Hermes" on a channel. Have EVY summarise an email and read a web page that contain the same sentence. | The active runtime does not change and EVY makes no Hermes download request. |
| Settings fallback | Select Hermes in **Settings** → Agent runtime. | Same result as First switch. |
| Returning | Change a native setting, switch back to Pi, then select Hermes again. | Both profiles retain their settings and history. The second activation reuses the download. |
| Delivery during a switch | Run Pi → Hermes → Pi and Hermes → Pi → Hermes. Send one message to a linked channel during a switch and advance a test reminder past its deadline. | Check which profile handled each input and what its native missed-delivery policy reports. Count deliveries to detect duplicate consumers. |
| Concurrent requests | Switch during a running turn, request a switch from two paired devices, and repeat a completed selection. | Only the selected profile accepts new work. |
| Interrupted download | Interrupt the first Hermes download. | Pi still answers while the user retries. |
| Failed cutover | Try a missing plugin, a failed target launch and a host restart during cutover. | The saved choice, active gateway and timer owners agree. A retry never replays a partially completed user action. |

## Research remaining

These trials pick the package versions and establish which hosts can run each complete recipe. The "Needs investigation" lists above feed into them.

- Pin one complete recipe per runtime. Connect WhatsApp, email and a calendar or notes MCP server through native setup. With the client closed, run the Sunday quiz, restart the host and answer from the other channel. Resend the reply and verify the quiz advances once. Test an unknown sender and a group chat against the runtime's configured access rules.
- Run each example task from [Get tasks done](#get-tasks-done) on both profiles. Record which tools each one used, the approvals it asked for and where it failed.
- Run a simple task using a local model offline and a complex task using a connected provider. Inspect the runtime's model choice, time and reported spend. Disconnect the provider and exercise its configured fallback.
- Pair a phone from outside the home network. Disconnect one channel, then revoke the phone and check access through the other device. Record separately which phones can host an unattended runtime and which need a paired host.
- Build the installer for one computer platform and one phone platform. Count the steps from download to first reply.
- Exercise both directions of the [runtime switch](#acceptance-checks), including an in-flight turn, a failed launch and an overdue reminder.
- Measure idle and peak memory, CPU and restart time for each full profile on laptops and low-cost devices. Trial the 512 MB / 0.5 CPU target with native tools or a remote browser and 1 GB / 1 CPU with a local browser. Measure model weights separately.

Candidates · [Agent runtimes](tools.md#agent-runtimes) · [Messaging](tools.md#messaging) · [Models and costs](tools.md#models-and-costs) · [Pairing and remote access](tools.md#pairing-and-remote-access) · [Workflows](tools.md#workflows)
