**EVY** · [Vision](vision.md) · **Roadmap** · [Tools and protocols](tools.md)

# Roadmap

Each milestone is complete when its completion criteria are met. Work on different milestones can overlap.

[What to build first](#what-to-build-first) · [Terms](#terms) · [1. Personal intelligence](#phase-1-personal-intelligence) · [2. Reusable skills and apps](#phase-2-reusable-skills-and-apps) · [3. Connected services](#phase-3-connected-services) · [4. People and markets](#phase-4-people-and-markets) · [5. Connected devices](#phase-5-connected-devices) · [6. Everyday computing](#phase-6-everyday-computing) · [7. EVY hardware](#phase-7-evy-hardware) · [What EVY builds and reuses](#what-evy-builds-and-reuses)

## What to build first

1. Use the [runtime checks](#runtime-checks) to shortlist candidates. Try a local model and job store, pair a phone with a computer, then run the same recurring task on a standalone phone. Choose a runtime after the task works across two channels.
2. Ask EVY to build a personal app. Test [publishing and discovery](#phase-2-reusable-skills-and-apps) from a second user's device.
3. Try the [same app with two providers](#phase-3-connected-services). A marketplace is a likely early service.
4. Have two people [share their availability](#phase-4-people-and-markets) to plan an activity. Separately, publish one listing and open it in two independently built apps.

## Terms

| Term | Meaning |
| --- | --- |
| **Intelligence** | The part of EVY that understands a request and decides what to run. |
| **Skill** | Instructions for carrying out a task. A skill may include tools that run code with the user's permission. |
| **App** | A screen and the logic behind it. A person can use an app without a language model. |
| **Routine** | A saved set of steps that EVY can run on request or on a schedule. |
| **Connector** | The piece that talks to one service provider, such as one ride company. |
| **Service provider** | A shop, driver or other business that fulfils a request. |
| **Model provider** | A company that runs an AI model on its own servers. |
| **Marketplace** | A group of buyers and sellers with its own rules. |
| **Index** | The list of published skills and apps that EVY searches. |
| **Shared catalogue** | A public list of things on offer, such as goods, drivers or restaurants. |
| **Component set** | The controls a renderer can draw on a screen. |
| <a id="sensitive-action"></a>**Sensitive action** | Paying, booking, sharing an address, or a device action with safety consequences, such as unlocking a door. EVY needs the user's permission before taking one. Users can withdraw permission at any time. |
| **EVY device** | Hardware sold or built to run EVY, described in [Phase 7](#phase-7-evy-hardware). |

## Phase 1: Personal intelligence

> Someone uses EVY on a phone, either standalone or paired with a computer. They start a recurring task in one channel and continue it in another.

### Completion criteria

- A first-time user can install EVY on a supported computer in one click, including a local model. They can pair a phone as its client or run EVY directly on a supported phone without a computer or model-provider account.
- The user links two channels of their choice. For example, they request a quiz in Telegram and answer by email. Before linking email, they see that their mail provider will handle the questions and replies. The lecture notes can stay on their device.
- A recurring task runs on schedule and survives a restart.
- Each Sunday, EVY uses the saved steps with that week's notes. It can replay local steps offline without asking a model to plan them again. If a new request could match two routines, EVY asks which one to run.
- A user can give a skill or app permission in advance: what to share, with whom, for what purpose and for how long. They can revoke it. Before sharing data outside that permission or using a new paid service or model provider, EVY shows what it would send and what it would cost, and asks for approval.
- The owner can revoke a device or channel. Work and group chats have no access to private task history. [Sensitive actions](#sensitive-action) run only on explicit consent given beforehand. When that consent expires, EVY asks again.

### Open questions

- Which tasks can modest hardware handle locally?
- Which channels can EVY use in each region, and what do they charge?
- How should people link channels and approve remote spending?

<details>
<summary>What to test</summary>

- <a id="runtime-checks"></a>On each candidate runtime, run the same four checks: a scheduled job, a restart mid-task, a tool call limited to one folder, and an approval prompt. On a laptop and a low-memory ARM board, measure setup time, peak RAM and power for the runtime and model separately.
- Try single, mixed and ambiguous requests. Record routing accuracy, false activations, completion time, full model calls and remote spend. Compare a local classifier with a small model.
- Pair a phone from outside the home network and revoke it. Confirm that its linked channels can be revoked separately. Run a task across two channels on both the paired and standalone phone. Reject private-history requests from unknown senders and group chats. Resend a message and check that the action happens once.

Candidates · [Agent runtimes](tools.md#agent-runtimes) · [Messaging](tools.md#messaging) · [Models and costs](tools.md#models-and-costs) · [Pairing and remote access](tools.md#pairing-and-remote-access) · [Workflows and permissions](tools.md#workflows-and-permissions)

</details>

## Phase 2: Reusable skills and apps

> Someone describes a personal app, EVY builds it, and another person can find the published app and use it with their own data.

### Completion criteria

- The creator can use the app on their device. EVY publishes its definition by default unless the creator asks to keep that app private. Credentials, personal settings, logs and user data stay private. Contributors can also publish reusable skills.
- A fresh install searches a local index, fetches the release it needs, verifies its source and caches that version. A download grants no access to the user's files or accounts.
- A downloaded app has controls the user can operate again without asking a model to recreate the screen.
- EVY limits executable code in both skills and apps to the operations the user approved.

### What the index stores

| Index entry | What Intelligence uses it for |
| --- | --- |
| Name, description, example intents, tags | Find relevant skills and apps using local search or a decision model. |
| Inputs, outputs and supported operations | Determine whether a skill or app fits the request. |
| Service provider, region, permissions and prerequisites | Filter options before downloading or requesting access. |
| Version, source, integrity hash and dependencies | Fetch and verify the correct release and reuse it later. |

Setup downloads a local copy of a public index that anyone can mirror. Entries point to releases, identify their publishers and include hashes to verify the downloaded contents. Each task loads the tool definitions it needs.

### Open questions

- Which screen format, event transport and renderer work best together on EVY devices?
- Which index format fits a small device?
- How should contributors review releases and revoke unsafe versions? When should an offline device stop using a cached release, and how should it handle revocation when it reconnects?
- Do skills and apps belong in one repository or several?

<details>
<summary>What to test</summary>

- Ask EVY to build a grocery basket and a surf forecast app. Verify default publication, discovery by a second user, and private creation on request. Generate both screens with each UI candidate, including EVY's existing server-driven UI. Compare valid output, token use, accessibility, task completion and whether a model can operate the controls without screenshots.
- Count the prompt tokens each option's component set needs. Render both screens natively on iOS with each option and record the adapter code and missing features. Rerun a saved screen offline with no model call.
- Search a synthetic index of 100,000 entries with local text and vector search. Compare skill metadata and structured records for lookup accuracy, latency, download size, disk, RAM and model input tokens. Add an entry without retraining anything. Fetch it on demand and rerun the pinned copy offline.
- Restart EVY after the simulated payment provider accepts a charge but before EVY records the result. Resume the job and check that the provider charged the user once. Try reading an unrelated file, sending private data and calling a tool the app was not granted. Exercise process isolation as well as approval and recovery.

Candidates · [Apps and interfaces](tools.md#apps-and-interfaces) · [Workflows and permissions](tools.md#workflows-and-permissions) · [Searching the index](tools.md#searching-the-index) · [Publishing skills and apps](tools.md#publishing-skills-and-apps)

</details>

## Phase 3: Connected services

> One app lets someone compare offers from at least two independent providers and complete the same task with either. A marketplace is a likely early service. Ride booking is another example.

### Completion criteria

- Two independent service providers authorize the integration. Each connector records the operations, credentials, permissions, versions and limits the service provider supports.
- The selected provider receives the order or booking only after the user approves it or grants permission in advance.
- The app completes the task, shows status updates and handles cancellation or failure. The user can choose a different provider before confirming. For a ride that requires a child seat, the app shows which companies can supply one.
- If a service provider offers no reliable, authorized route, EVY asks the user to finish the task or choose another one. The service provider handles fulfilment.

### How to reach a service provider

1. **Public API.** Use a documented, authorized API when available, including a commerce protocol the service provider already speaks, such as UCP, ACP or Beckn. Record the connector for reuse.
2. **MCP.** MCP is a standard way for a service to offer tools to an assistant. Use the service provider's MCP tools if they cover the task.
3. **Agent-ready website.** Some websites publish actions an assistant can call directly in the page, using WebMCP. Use those where offered.
4. **API discovery.** Only when the user asks, investigate undocumented interfaces where the service provider permits it and the use is lawful. Never bypass access controls, rate limits or security measures. Test and maintain the resulting connector.
5. **Phone call.** With permission, contact the service provider directly, such as a restaurant. Identify Intelligence as an AI at the start of the call and confirm any booking or order within the user's authority.
6. **Android automation.** As a last resort, test agent-controlled Android apps on a supported device or emulator, where permitted. Avoid bypassing app restrictions.

When a provider offers no suitable structured interface, a permitted browser workflow is another fallback.

### Open questions

- Which service providers will participate, and what would they gain?
- Who will maintain the connectors when their interfaces change?

<details>
<summary>What to test</summary>

- Use two willing providers in the same domain. Compare their offers, choose one, complete the task and handle an update and a failure. Repeat through the same app with the other provider. Check a feature only one provider offers.
- Replay a saved connector without a model where possible. Compare time, cost and maintenance with permitted browser automation.

Candidates · [Service connectors and commerce](tools.md#service-connectors-and-commerce) · [Payments](tools.md#payments) · [Phones](tools.md#phones)

</details>

## Phase 4: People and markets

> Two people find a time to meet. A seller advertises an item once, and buyers can discover it through apps of their choice.

### Completion criteria

- With permission, EVY reads each person's own calendar.
- Each person chooses what to share, with whom, for what purpose and for how long. Revoking access stops future requests. It cannot erase personal data someone already copied. If I share my free evenings to plan dinner and later take that back, their EVY can't ask again, but they still know I was free on Thursday.
- Users can choose where to shop, for example Amazon, eBay or an EVY marketplace. For a purchase, the app shows fees, available buyer protection and who handles refunds or disputes. EVY aims to charge no platform fee.
- A seller exposes an item using a common listing standard. Independent apps can read the same listing, including while the seller's device is offline.
- Each service applies its own trading rules and provides a route for human review.

### Publishing a listing

The shared standard covers what a seller offers. A grocery network, a secondhand marketplace or an electronics store can use it. Anyone can build an app to search, display or share listings. Buyers and sellers choose how to bid, pay, arrange pickup or organise delivery.

### Open questions

- Which identity, insurance, payment and dispute arrangements does each activity need?
- Which duties fall to EVY, each service provider and each participant in the market where it operates?
- Who may write to each shared catalogue, and who removes spam and stale listings?
- For activities such as rides with strangers, how can participants check eligibility and insurance while keeping ID documents private?
- Do sellers gain customers without a subsidy?

<details>
<summary>What to test</summary>

- Share free/busy times between two people without disclosing their calendar entries. Check expiry and revocation.
- Publish a secondhand item once. Find it in one app and share it through another. Try a purchase with agreed pickup, check the fees before payment, then test a failed delivery, a refund and a prohibited listing.
- Publish a listing to a Freenet shared catalogue, take the publisher offline and read it from another node. Update and remove the listing, then try an unauthorized write. Measure node RAM and power on a low-memory ARM board. Compare with Beckn and with signed JSON over HTTPS.

Candidates · [Calendars](tools.md#calendars) · [Identity and listings](tools.md#identity-and-listings) · [Service connectors and commerce](tools.md#service-connectors-and-commerce) · [Payments](tools.md#payments)

</details>

## Phase 5: Connected devices

> EVY coordinates a service with a physical device. The user decides which device actions it can take.

### Completion criteria

- EVY triggers a permitted device action from a service event and says so when it cannot confirm the result. When a delivery arrives, EVY turns on the porch light if the user has allowed it. If the switch stops responding, EVY tells the user it couldn't confirm the light came on.
- Manual control still works. Device permissions and safety checks run independently of the model, and [sensitive actions](#sensitive-action) require explicit consent given beforehand.

### Open questions

- Which devices report their actual state after a command?
- Which device actions count as sensitive?

<details>
<summary>What to test</summary>

- Switch a light and read its state with the internet disconnected. Interrupt the connection, return stale state and deny a command. Check what the user sees in each case.
- Switch a light and check its reported state. Read a sensor and detect a stale reading. Test the local command offline, then test the full delivery event with the service connected.

Candidates · [Home devices](tools.md#home-devices)

</details>

## Phase 6: Everyday computing

> Someone can start everyday tasks from EVY on their phone, including calls, messages and access to essential services. EVY can hand a task to an existing secure app.

Essential services are emergency calls, maps, banking and payments, and the tickets or ID passes people use daily.

### Completion criteria

- Everything in the milestone works with a screen reader and large text on. Basic offline tasks keep working when the network drops.
- The phone opens the controls the task needs. Asking for a train ticket opens the pass in Wallet. Banking and payment tasks can open the user's banking or payment app.

### Open questions

Which essential services does a stock phone prevent EVY from reaching?

<details>
<summary>What to test</summary>

- On supported phones, try an emergency-call handoff in a test environment, maps, banking, payments and a saved ticket. Check the handoff with a screen reader and large text. Disconnect the network and open a locally saved pass. Compare a web client, an Android launcher and iPhone shortcuts.
- Record each platform restriction that prevents a task. [Phase 7](#phase-7-evy-hardware) uses that list.

Candidates · [Phones](tools.md#phones) · [Apps and interfaces](tools.md#apps-and-interfaces) · [Models and costs](tools.md#models-and-costs)

</details>

## Phase 7: EVY hardware

> Someone can switch on an EVY phone or a home device and use EVY straight away. A smartwatch or another form factor could follow.

### Completion criteria

- The complete home device has a $50 item-price target and runs the [Phase 1 assistant](#phase-1-personal-intelligence). Users choose how they run it and pay their own running costs.
- An EVY phone supports the everyday tasks in [Phase 6](#phase-6-everyday-computing), including handoffs to secure apps.
- People can build the home device from published parts and instructions.

### Open questions

- Which Phase 6 tasks need hardware or platform access that a stock phone cannot provide?
- Should a reference phone run Android or Linux?
- Which complete home device can meet the purchase-price target?

<details>
<summary>What to test</summary>

- Price the complete home device, including memory, storage, power supply and case.
- Run a recurring local task, restart the device and continue the task from a paired phone across two channels.
- Test the EVY phone against the platform restrictions recorded in Phase 6 and document which tasks still need a handoff.

Candidates · [EVY hardware](tools.md#evy-hardware) · [Phones](tools.md#phones)

</details>

## What EVY builds and reuses

| Reuse | Build or extend for EVY |
| --- | --- |
| [Local and hosted models](tools.md#models-and-costs) | Route familiar requests to saved routines. Apply the user's permissions before anything goes to a model provider. |
| [An existing agent runtime](tools.md#agent-runtimes) and [messaging gateways](tools.md#messaging) | Package a one-click install, pair devices and keep private task state across linked channels. |
| [EVY's server-driven UI or existing UI projects](tools.md#apps-and-interfaces) (undecided) | Generate and render apps. Contribute missing controls upstream. |
| [Operating systems, browsers and isolation tools](tools.md#workflows-and-permissions) | Enforce file, network and account permissions when an app runs. |
| [Skill formats](tools.md#publishing-skills-and-apps), [local search](tools.md#searching-the-index) and package distribution | Search the index, verify downloads and cache pinned versions. |
| [Service and data protocols](tools.md#service-connectors-and-commerce) | Keep connectors reusable. Share only the data an activity requires. |
| [A peer-to-peer network](tools.md#identity-and-listings) | Publish shared catalogues that stay available without an EVY server. |
