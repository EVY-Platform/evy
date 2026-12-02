[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md) · [LLM runtimes](#pi-and-hermes)

# Phase 1: Personal intelligence

See [Completion criteria](roadmap.md#phase-1-personal-intelligence) in the roadmap.

## User experience

These scenarios assume I am on my own computer, where EVY can use the browser and apps I am already signed in to. Where a new device or phone differs, it is noted under the scenario.

### Install and first conversation

1. I install EVY with one click.
2. There is no account to create and nothing to set up.
3. I can start chatting straight away.
4. I type a request and watch EVY reply, including what it did to get the answer.

### Pair another device

I install EVY on a second device the same way:

| | Same Wi-Fi | Over the internet |
| --- | --- | --- |
| Trigger | EVY notices my other device nearby, or I mention "my computer is already connected". | I mention "my computer is already connected". |
| Action | A "Pair with new device" notification pops up on my first device. Tapping it shows a QR code to scan. | EVY asks me to open my first device and ask it to pair. That device then shows a QR code to scan. |
| If I say no | EVY stops and remembers not to ask again. | EVY stops. |

Once paired, on Wi-Fi or over the internet:

1. My second device shows the same conversations.
2. I can start a conversation on my computer and continue it on my phone, and the other way round.
3. I can remove a device by asking for it.

### Link channels

I say "I want to message you on WhatsApp", or email, or ask for something that needs WhatsApp or email. EVY finds the WhatsApp and email accounts I am already signed in to in my browser or apps and links them, without asking me for an account or address if it can.

Once linked:

1. EVY sends me a first message there, so I know where to find it.
2. I can message EVY on WhatsApp or email, with the EVY app closed.
3. EVY only answers me. Other senders and group chats never see my conversations.
4. I unlink WhatsApp or email by asking for it. The other keeps working.

On a new device or phone, or sometimes on my computer, EVY has no signed-in accounts to find. It shows me a code to scan, or a button to tap when WhatsApp is on the same phone, and asks for my email address, and my password if needed.

### Get tasks done

| I ask | What happens |
| --- | --- |
| "Summarise the emails I got today." | EVY reads my mailbox and replies with a short summary and the messages that need an answer. |
| "Is the 6pm flight to Melbourne on time?" | It looks up the schedule on the web and replies with times and the source. |
| "Quiz me on chapter 4 for my biology test." | It asks one question at a time, marks each answer and keeps the score wherever I answer from. |
| "Make a five-slide presentation about our surf trip." | It produces a presentation I can open or receive as an attachment. |
| "Research the best e-bikes under $2,000." | It searches, reads several sources and replies with a comparison and links. |

### Schedule recurring tasks

1. I say "Quiz me every Sunday at 9am on my biology class."
2. Each Sunday the quiz arrives, even with the EVY app closed, as long as at least one of my devices with EVY is on.
3. I list, pause or remove schedules by asking: "what have you got scheduled?", "pause the Sunday quiz", "stop the Sunday quiz".
4. If all my devices were off at 9am, EVY messages me when the first one comes back on and asks if I still want the quiz.

### Use a calendar or notes account

1. I ask for something that needs my calendar or notes, like "What's on Thursday?", or say "connect my calendar".
2. EVY finds the calendar or notes account I am already signed in to in my browser and answers.
3. From then on EVY can use that account for anything I ask, including scheduled tasks. "Add my quiz score to my study notes" adds it to my notes.
4. I disconnect an account by asking for it.

On a new device or phone, EVY opens the service's sign-in first. I sign in once, with nothing to copy or paste, and EVY picks my request back up.

### Switch runtime

1. I say "I heard about this cool Hermes agent I could use, can you switch?", in EVY, on WhatsApp or by email.
2. EVY keeps answering while Hermes downloads and sets itself up. I see the progress in the conversation.
3. If Hermes needs me to sign in, EVY opens the sign-in. Then it switches. From then on Hermes answers, including after I restart my device.
4. My schedules keep running. My history and connected accounts do not move to Hermes. They are waiting for me when I say "switch back".

### See provider and costs

1. I ask "which model are you using?", "what did that cost?", "what have I spent this month?" or "how much of my plan is left?"
2. EVY names the AI model and provider.
3. When I pay per use, it gives an estimate in dollars for a task, today, this week or this month.
4. When I use a plan, it tells me how much of the plan I have used, how much a task used and when the limit resets.
5. When a task ran on my device's own model, it says the task was free.

### GUI

Everything above happens in conversation. **Settings** is a small fallback with two entries, Agent runtime and **Configure**. It helps when I

- want to check at a glance what is set up: which agent is active, where I can message EVY, my connected accounts, the model in use and what I have spent.
- want to change detailed settings, such as what EVY may do without asking me.
- prefer tapping to typing for a one-off change, like switching to Hermes or signing in to my calendar.

## Technical capabilities

| # | Capability | Needed for | Provided by |
| --- | --- | --- | --- |
| 1 | Packaged installer with Pi bundled, per platform | One-click install | EVY |
| 2 | Process supervisor that starts the saved runtime on launch and boot, health-checks it and restarts it | Every criterion | EVY host |
| 3 | Background service that keeps the runtime and its consumers alive with the client closed | Channels, schedules | EVY host |
| 4 | Device pairing, remote reachability and revocation | Pair another device | EVY |
| 5 | Session view in each client that sends requests to the host and streams the runtime's replies, tool activity, files and approval prompts | Tasks across devices | EVY client over the runtime's native interface |
| 6 | Channel consumers for WhatsApp and email with sender linking, access rules and duplicate handling | Link two channels | Runtime plugins |
| 7 | [Schedule tool](#schedule-tool): an MCP server that keeps my schedules, sends each due prompt back to the active runtime and records run history | Recurring tasks | EVY host |
| 8 | Tools for web search, page fetch, browsing, files and document output | Tasks | Runtime tools and extensions |
| 9 | MCP connections to a calendar or notes account, with sign-in | Calendar or notes in a task | Runtime MCP support |
| 10 | A local model for simple tasks, plus model provider sign-in, model selection and fallback | Simple tasks offline, complex tasks | Runtime |
| 11 | Usage ledger: one row per turn with model, provider, tokens, estimated cost and sign-in type, plus plan usage before and after | See provider and costs | EVY host, from figures the runtime reports |
| 12 | Tool permissions and approvals | All tool use | Runtime |
| 13 | Conversations and memory that persist across restarts and devices | Tasks across devices | Runtime |
| 14 | Setup steps opened from the conversation (channel linking, account and provider sign-in), with **Configure** in Settings as the fallback into the active runtime's native setup | Channels, accounts, providers | EVY |
| 15 | Runtime selection: saved choice, setup recipes, Hermes download and a switch sequence with rollback | Switch runtime | EVY host |

EVY builds rows 1 to 5, 7, 11, 14 and 15. The runtime and its plugins supply the rest through their own features. EVY does not wrap them in a shared interface.

```mermaid
flowchart LR
    phone["EVY client<br/>paired device"] -->|"pairing link"| host
    subgraph device["Host device"]
        host["EVY host<br/>supervisor · pairing · schedules · runtime selection"] --> runtime["Active runtime<br/>Pi or Hermes"]
    end
    runtime --> channels["WhatsApp · email"]
    runtime --> accounts["MCP servers<br/>calendar · notes"]
    runtime --> models["Local model · model provider"]
```

### Schedule tool

EVY's host keeps my schedules and offers them to the active runtime as an MCP server, so one list works with Pi and Hermes.

- **Tools.** `schedule_create`, `schedule_list`, `schedule_pause`, `schedule_resume`, `schedule_remove` and `schedule_run_now`.
- **Prompts only.** A schedule stores when to run, a prompt and where to send the reply. It never stores a shell command or a script.
- **Firing.** When a schedule is due, the host sends its prompt back to the active runtime through the runtime's native interface. The runtime runs it under its own permissions. The host executes nothing itself.
- **Marked as scheduled.** A fired prompt arrives labelled as a scheduled task, not as a message from me. A scheduled run cannot create or change schedules. The host enforces this, because Pi cannot tell the two apart.
- **Missed runs.** The host records each due time once. If all hosts were off, the first one back asks me whether I still want it.
- **One list.** The starter profiles leave out `pi-schedule` and switch off Hermes's built-in cron tool. Schedules stay in the host when I switch runtime.
- **History.** The host logs each run with its due time, start time and result.

### Pi and Hermes

EVY ships with Pi and starts it on first launch. Hermes is the second runtime, downloaded when I first switch to it. Only one profile is active at a time.

| | Pi | Hermes |
| --- | --- | --- |
| Role | Bundled default | Optional, downloaded on first switch |
| Why | MIT licence, which can ship inside GPL-3.0-only EVY. TypeScript SDK and RPC mode match EVY's stack. Small core, with channels added as extensions. | MIT licence. The messaging gateway and profiles are built in, so fewer plugins need pinning. |
| Main risk | Channels are third-party extensions. Extensions run with host privileges. Tools run without asking unless an approval extension is added. | Larger install. In-process plugins need containment. An interrupted turn can need explicit resolution after a restart. |

Both scored highest among the candidates reviewed in earlier desk research. Neither has been benchmarked on EVY's target devices.

#### Starter profiles

Each runtime ships with a starter profile that covers the completion criteria using native features and plugins.

| Capability | Pi | Hermes |
| --- | --- | --- |
| Recurring work | Connect EVY's [schedule tool](#schedule-tool) in Pi's MCP configuration with `"exposure": "direct"`. Install no scheduler extension. The host fires each prompt with the RPC `prompt` command and `followUp`. [Pi MCP](https://docs.pi.dev/latest/mcp) · [Pi RPC](https://docs.pi.dev/latest/rpc) | Connect EVY's schedule tool under `mcp_servers` and switch off the built-in cron tool. The host fires each prompt through the runs API. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes API server](https://hermes-agent.nousresearch.com/docs/user-guide/features/api-server) |
| Channels | Trial WhatsApp for inbound chat and an email channel extension for replies. Verify that the linked sender can continue the same quiz after restart. [WhatsApp-Pi](https://pi.dev/packages/whatsapp-pi) · [Pi channel extensions](https://pi.dev/packages/@ai-outfitter/channels) | Configure WhatsApp and email in the messaging gateway. Check sender pairing and cross-channel replies. [Hermes messaging](https://hermes-agent.nousresearch.com/docs/user-guide/messaging) |
| Model routing | Select providers in Pi. A virtual model can choose the underlying model per request. [Pi virtual models](https://docs.pi.dev/latest/virtual-models) | Configure the profile's model, provider and fallback. [Hermes models](https://hermes-agent.nousresearch.com/docs/user-guide/configuring-models) |
| Tools, approvals and accounts | Load extensions and connect an MCP server in Pi. Use Pi's tool settings and any approval extension chosen for the profile. [Pi extensions](https://docs.pi.dev/latest/extensions) · [Pi MCP](https://docs.pi.dev/latest/mcp) | Enable built-in toolsets, plugins and MCP servers in the Hermes profile. Configure its native approvals and sign in to each service there. [Hermes MCP](https://hermes-agent.nousresearch.com/docs/user-guide/features/mcp) · [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |
| Conversations and memory | Pi owns sessions. Trial a Pi memory extension if recall across conversations is needed. [Pi documentation](https://docs.pi.dev/) | The profile holds conversations, memories and gateway state. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

When a capability is missing, try another runtime plugin or MCP integration and document the gap in that profile.

### Host and installation

The host is a small supervisor around the runtime. It starts the saved runtime on launch and boot, checks its native interface responds, restarts it after a crash and stops it cleanly. It also runs pairing, the [schedule tool](#schedule-tool) and the runtime switch.

- **Computer.** One installer contains EVY, Pi and the pinned starter-profile plugins. It registers a background service so schedules and channels work with the window closed.
- **Phone.** A phone is always a client. Whether it can also be a host is open. No runtime has verified unattended execution on iOS or across Android sleep, and app store rules limit downloading executables such as Hermes. A phone that cannot host needs a paired computer or home device.
- **Resource targets.** 512 MB RAM and 0.5 CPU for the profile with native tools or a remote browser. 1 GB and 1 CPU with a local browser. Model weights are measured separately.

Tested on Pi 1.7.0 with a stand-in model

- Pi starts from its configuration files, with no terminal or sign-in.
- It calls the model only during a turn.
- One process uses about 125 MB.
- Closing Pi's input during a turn cancels the turn, so the host waits for the turn to finish.

Needs investigation

- Packaging per platform, code signing and whether GPL-3.0-only EVY can ship through each app store.
- Which phones can host an unattended runtime, and what I see when I start on a phone, before I pair a host.
- How the local model reaches a fresh install, bundled or downloaded on first launch, and how long I wait for the first reply.

### Pairing and remote access

A client must reach a host on the same Wi-Fi and from outside the home network, with no account and no router setup.

- **Start with** [Iroh](tools.md#pairing-and-remote-access). The host shows a QR code containing its public key. The phone dials that key, connects directly where it can and falls back to a relay.
- **Same Wi-Fi.** mDNS / DNS-SD finds the host without the relay. iOS asks for local network permission.
- **Revocation.** The host keeps the list of paired device keys. Removing a key blocks that device on its next connection.
- **Session view.** Each client talks to the active runtime through the host. Pi uses RPC mode. Hermes uses an EVY platform plugin.
- **Two hosts.** Each host keeps its own copy of my conversations. When a turn ends, it sends the new entries to my other host, which adds them without calling the model.
- **Order.** If I use both hosts at once, each ends up with the same entries in a different order. Nothing is lost. Phase 1 accepts this, and the client sorts by time so I see one order everywhere.

Tested with two hosts and a stand-in model

| | Pi 1.7.0 | Hermes 0.23.6 |
| --- | --- | --- |
| A message becomes a turn | RPC `prompt` | Platform plugin |
| Reply text streams | Yes | With `streaming.enabled` |
| Add another host's entries, no model call | Yes | Yes |
| Next reply uses them | Yes | Yes |
| Same entries sent twice | Duplicated | Duplicated |
| Entries arrive during a turn | Land inside the turn | Land inside the turn |
| Restart | Conversation intact | Conversation intact |

The host fixes the two failures. It skips entries it already has and waits for a running turn to finish. On Pi it also attaches incoming entries to the end of its own copy, or the model never reads them.

Needs investigation

- Whether a different order on each host changes answers with a real model.
- Conversations with tool calls, and long ones the runtime has shortened.
- Whether my hosts' clocks agree closely enough to sort by time.
- A supported way to add entries. Both runtimes only offer private ones today.
- Whether the Hermes plugin carries tool activity, approvals and cancel.
- Direct-connection rate on mobile networks, and whether EVY must run its own relay. Iroh's public relays are rate-limited with no uptime guarantee.
- How the client renders two different native interfaces.
- Compare WireGuard with Headscale against Iroh.

### Channels and schedules

A channel needs a running consumer that can wake the agent. An MCP server that lets the agent read a mailbox during a turn only covers the read. Test incoming delivery with the EVY client closed. Schedules are kept by EVY's [schedule tool](#schedule-tool), not by the runtime.

- **Pi runs channels as extensions.** Each host keeps a supervised Pi process running so they stay connected.
- **Hermes runs channels in its gateway.** The host keeps the gateway running for the `evy` profile.
- **Sender linking.** Each channel links one sender to me. A reply is matched to me and to the task before EVY acts. Email adds the mail provider's DMARC result as a check on the sender's domain.
- **Duplicates.** A resent reply must advance the quiz once. This depends on each channel plugin's handling of message IDs.
- **Cross-channel.** A quiz asked on WhatsApp and answered by email needs both channels to resolve to the same conversation.

Tested on Pi

- MCP tools load in RPC mode. The server needs `"exposure": "direct"` in `mcp.json`.
- The host can fire a prompt while Pi is idle or during a turn.
- A prompt waiting behind a turn is lost if Pi stops.
- Pi cannot tell a scheduled run from a message from me, so the host has to.

Needs investigation

- How each WhatsApp integration connects, and whether WhatsApp's terms allow it for a personal assistant.
- Whether Pi's two channel extensions share one conversation, or need a different plugin.
- How a scheduled run's reply reaches WhatsApp or email in each runtime. The MCP call does not carry the channel I asked from.
- What a scheduled run may do when I am not there to approve it.
- How the host tells a schedule I asked for from one requested by content EVY read.
- Which host fires a schedule when two are on, and how the list is shared between hosts.
- Telegram and Web Push as alternatives. See [Messaging](tools.md#messaging).

### Tools and connected accounts

| Task | What the profile needs | Candidates |
| --- | --- | --- |
| Summarise emails | Mailbox read access during a turn | The email channel's mailbox, or an IMAP / JMAP MCP server |
| Check flight schedules | Web search and page fetch. A browser for pages that need rendering. | Runtime web tools, [Playwright](https://playwright.dev/) locally, [Browserless](https://github.com/browserless/browserless) remotely |
| Quiz me | Conversation state, channels and EVY's schedule tool | Native, plus the schedule tool |
| Design a presentation | File writing, a slide format I can open, delivery to the client or as a channel attachment | Runtime file tools. Format to be chosen. |
| Research | Search, fetch and a long turn that reports sources | Runtime web tools |
| Calendar or notes | MCP server with account sign-in | CalDAV for calendars. Notes server to be chosen. See [Calendars](tools.md#calendars). |

I change tools, approval settings and MCP connections through **Configure**. I enter secrets through the runtime's or provider's sign-in flow and they stay in that runtime's storage. A calendar connected to both profiles is signed in twice.

Permissions use each runtime's native approvals. A shared EVY permission layer is deferred. See [Optional agent permissions](optional_permissions.md).

Tested on Pi

- Pi runs every tool without asking, including shell commands.
- The tool list is set when Pi starts.

Needs investigation

- How a runtime on my computer uses the browser and apps I am already signed in to for WhatsApp, email, calendar and notes, and which operating system permissions that needs.
- Which calendar and notes MCP servers to pin, and whether each signs in without me copying keys.
- How a generated file reaches a paired phone.
- Whether a local browser fits the 1 GB target, or the starter profile uses a remote one.
- Which approval settings give the fewest prompts while still asking before a send or a purchase.

### Models, providers and costs

- **Providers.** I sign in to a model provider through the runtime. Pi can route per request with a virtual model. Hermes sets a model, provider and fallback per profile.
- **Local model.** Required on every host. A simple task runs offline on a local model served by [llama.cpp](tools.md#models-and-costs). Gemma 4 E2B and Qwen3.5 2B are the first models to test.
- **Costs.** The host keeps a usage ledger with one row per turn: task, what started it (me, a schedule or a channel), runtime, model, provider, tokens, estimated cost and sign-in type (plan, pay per use or local). Neither runtime totals a calendar month, and a month can span a runtime switch.
- **Plan usage.** Before and after a turn, the host reads how much of each plan limit is used and when it resets, and keeps the answer for a minute. A task's share is the difference.
- **Estimates.** Dollar figures are list-price estimates. EVY never shows plan usage as money spent. It reports a model with no known price as unpriced, not $0.

From docs and source on 2 December 2026, not run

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

Needs investigation

- Whether Claude Code under a plan draws on the 5-hour and weekly limits or a separate monthly credit. Reports conflict on a change announced for 15 June 2026.
- Whether the Claude endpoint reports a Fable limit, and where a Grok plan reports its limits.
- Whether each Claude Code bridge records usage in the runtime or only in Claude Code's own logs.
- Whether the host sees usage from Pi channel extensions that run their own sessions, such as `whatsapp-pi`.
- How two hosts share the ledger.
- Known undercounts: Hermes sub-agent runs ([#92004](https://github.com/NousResearch/hermes-agent/issues/92004)) and Pi's pricing of OpenAI's dearer service tiers ([#12308](https://github.com/earendil-works/pi/issues/12308)).
- Fallback behaviour when the provider is disconnected.
- Tool-call accuracy of small local models on the Phase 1 tasks.
- Which local model fits a low-cost host. The smallest one in [tools](tools.md#running-models-locally) is 1.28 GB, and the 512 MB target leaves model weights out.

### Switching runtimes

EVY ships with Pi and starts it on first launch. I switch to Hermes by asking for it, in an EVY client or on a linked channel, or in **Settings** → Agent runtime. EVY then downloads, installs and configures Hermes with the proper settings. The host only acts on a request I make. Content the runtime reads during a task cannot trigger a switch.

#### What EVY saves

EVY remembers one choice per host. After I select Hermes, the entire runtime preference is

```json
{
  "active_runtime": "hermes"
}
```

When the preference is absent, EVY uses the bundled `pi`. On later launches it starts the saved runtime.

#### Setup recipes

EVY ships one setup recipe per runtime. Each recipe

- pins a tested runtime and the plugins its starter profile requires
- identifies the native setup and launch commands
- describes how to stop the runtime's background processes
- accounts for plugins that store files or register background workers outside the profile directory

EVY applies a recipe on first setup. Returning to a configured profile reuses my settings.

#### Native configuration

| Choice | Native configuration | What **Configure** opens |
| --- | --- | --- |
| Pi | A dedicated Pi agent directory selected with `PI_CODING_AGENT_DIR` and a dedicated working directory for project-scoped extensions. | Pi's configuration and package commands in that environment. The profile supplies its scheduler, channels, model selection and MCP connections. [Pi environment](https://docs.pi.dev/latest/environment-variables) · [Pi extensions](https://docs.pi.dev/latest/extensions) |
| Hermes | A named Hermes profile such as `evy`. Target it explicitly with `hermes -p evy` when opening setup or operating the gateway. | The profile's native setup (`hermes -p evy setup`), model settings and messaging configuration. [Hermes profiles](https://hermes-agent.nousresearch.com/docs/user-guide/profiles) |

I change providers, tools, approval settings and MCP connections through **Configure**. The runtime and its plugins read those settings directly. I enter secrets through the runtime's or provider's sign-in flow.

#### Switch sequence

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
    start --> commit["4. Save the selection, enable the target's session view, triggers and channels"]
```

| Step | What the host does |
| --- | --- |
| 1. Prepare | On the first switch to Hermes, download and install the pinned Hermes release and required plugins, then apply the Hermes starter configuration. On later switches, reuse the installation and native profile. Show download and setup progress and open native sign-in if needed. Keep the target's triggers and listeners disabled during setup. |
| 2. Drain | Let an active turn finish, or let me cancel it through the current runtime. Stop accepting new inputs in that profile. Hold scheduled prompts in the host. Pause the profile's channel consumers, including external timers its plugins installed. Verify they have stopped before enabling the target. |
| 3. Start | Start the target and check that its native interface responds. |
| 4. Commit | Save the active selection atomically. Expose the target's session view and enable its channels. New requests and held scheduled prompts go to this profile. |

The host serializes switches, so two paired devices cannot activate different profiles at once. A profile whose background work cannot be paused independently needs a different plugin for the MVP recipe.

| Failure | Result |
| --- | --- |
| Preparation fails | The current profile stays active. |
| A later step fails | The host stops the target and restores the previous selection and its services. |
| The switch is interrupted | The host reconciles running services with the saved selection before enabling delivery. |
| The host cannot confirm shutdown | EVY shows which runtime needs attention and keeps the other one's consumers stopped. |

#### What stays behind

| Item | After a switch |
| --- | --- |
| A Sunday quiz created in Pi | Keeps running. The schedule lives in the host and its prompt goes to whichever runtime is active. The quiz's earlier conversation stays in Pi. |
| Sessions, memory, tool grants and account links | Follow each runtime's own storage rules. |
| My spending history | Stays in the host's ledger, so a month that spans a switch still adds up. |
| A calendar connected to both profiles | Both runtimes see the same remote events through MCP. The shared calendar does not transfer a conversation or give the other runtime account access. |

#### Acceptance checks

| Scenario | Do | Verify |
| --- | --- | --- |
| Fresh install | Launch EVY. | Pi starts with its starter profile and can use a native tool. EVY displays no runtime chooser and makes no Hermes download request. |
| First switch | On a fresh install, say "Switch to Hermes" in the EVY client. Then restart EVY. | EVY downloads Hermes, applies its configuration and serves the next request with Hermes, with no confirmation step. Hermes starts again after the restart. |
| Channel request | Say "Switch to Hermes" on a linked channel. | Same result as First switch. |
| Request from someone else | Have an unknown sender say "Switch to Hermes" on a channel. Have EVY summarise an email and read a web page that contain the same sentence. | The active runtime does not change and EVY makes no Hermes download request. |
| Settings fallback | Select Hermes in **Settings** → Agent runtime. | Same result as First switch. |
| Returning | Change a native setting, switch back to Pi, then select Hermes again. | Both profiles retain their settings and history. The second activation reuses the download. |
| Delivery during a switch | Run Pi → Hermes → Pi and Hermes → Pi → Hermes. Send one message to a linked channel during a switch and advance a test reminder past its deadline. | Check which profile handled each input and that the reminder fired once, in the profile active after the switch. Count deliveries to detect duplicate consumers. |
| Concurrent requests | Switch during a running turn, request a switch from two paired devices, and repeat a completed selection. | Only the selected profile accepts new work. |
| Interrupted download | Interrupt the first Hermes download. | Pi still answers while I retry. |
| Failed cutover | Try a missing plugin, a failed target launch and a host restart during cutover. | The saved choice and active gateway agree, and no scheduled prompt was lost or sent twice. A retry never replays a partially completed action. |

### Research remaining

These trials pick the package versions and establish which hosts can run each complete recipe. The "Needs investigation" lists above feed into them.

- Pin one complete recipe per runtime. Connect WhatsApp, email and a calendar or notes MCP server through native setup. With the client closed, run the Sunday quiz, restart the host and answer from the other channel. Resend the reply and verify the quiz advances once. Test an unknown sender and a group chat against the runtime's configured access rules.
- Run each example task from [Get tasks done](#get-tasks-done) on both profiles. Record which tools each one used, the approvals it asked for and where it failed.
- Run a simple task using a local model offline and a complex task using a connected provider. Inspect the runtime's model choice, time and reported spend, and compare the ledger's figure for that task with the provider's bill. Disconnect the provider and exercise its configured fallback.
- Pair a phone from outside the home network. Disconnect one channel, then revoke the phone and check access through the other device. Record separately which phones can host an unattended runtime and which need a paired host.
- Build the installer for one computer platform and one phone platform. Count the steps from download to first reply.
- Exercise both directions of the [runtime switch](#acceptance-checks), including an in-flight turn, a failed launch and an overdue reminder.
- Measure idle and peak memory, CPU and restart time for each full profile on laptops and low-cost devices. Trial the 512 MB / 0.5 CPU target with native tools or a remote browser and 1 GB / 1 CPU with a local browser. Measure model weights separately.

Candidates · [Agent runtimes](tools.md#agent-runtimes) · [Messaging](tools.md#messaging) · [Models and costs](tools.md#models-and-costs) · [Pairing and remote access](tools.md#pairing-and-remote-access) · [Workflows](tools.md#workflows)
