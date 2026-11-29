[Vision](vision.md) · **Roadmap** · [Tools and protocols](tools.md) · [LLM runtimes](llm_runtimes.md)

# Roadmap

| Term | Meaning |
| --- | --- |
| **Skill** | Instructions for carrying out a task, including code and simply UI. |
| **App** | A screen and the logic behind it. A person can use an app without an LLM. |
| **Connector** | The piece that talks to one service provider, such as one ride company. |
| **Service provider** | A shop, driver or other business that fulfils a request. |
| **Model provider** | A company that runs an AI model on its own servers. |
| **Marketplace** | A group of buyers and sellers with its own rules. |
| **Agent runtime** | The local engine that runs the model loop, invokes EVY's tools and resumes waiting tasks. |

## Phase 1: Personal intelligence

> Someone uses EVY on a phone or computer. Tasks work accross devices, be scheduled, and operate on any programs, websites or APIs it has access to. External model providers can be connected if approved for complex tasks.

### Completion criteria

A user can
- install EVY on a phone or computer in one click, and pair another device
- link two channels of their choice (Whatsapp and Email)
- get tasks done like summarize emails, check flight schedules, quiz the user for a test, design presentation, research
- schedule recurring tasks
- give permissions to EVY to access data such as calendar or notes
- give permissions to EVY to give access to data to other tools such as external model providers
- hot-swap the agent runtime for another runtime on EVY's allowlist without losing tasks, schedules, permissions or history

In order to perform these tasks, EVY can
- use browsers and APIs
- use code, decision models and local LLM to use the right tools and skills
- subcribe to model providers if approved
- connect to model providers if the user has existing accounts
- budget and monitor external provider costs with the user

### Hot-swappable agent runtimes

EVY does not lock users into a single agent runtime. Users can hot-swap between runtimes on EVY's allowlist while EVY keeps schedules, permissions, channels and history intact; runtimes join the allowlist by supplying install instructions, an adapter and passing EVY's conformance checks. See [LLM agent runtimes](llm_runtimes.md) for the required runtime features, allowlist criteria and candidate evaluation.

### Research remaining

- Define EVY's runtime interface, install manifest format and conformance test suite. Test at least two allowlisted runtimes on low-cost mobile devices and laptops for scheduled jobs, a restart mid-task, a tool call limited to one folder, an approval prompt and hot-swapping without losing state.
- Try single, mixed and ambiguous requests. Record routing accuracy, false activations, completion time, full model calls and remote spend. Compare a local classifier with a small model.
- Pair a phone from outside the home network. Start a task in one channel and continue it in another. Repeat with EVY running on a standalone phone.
- Disconnect one channel and confirm the other still works. Then revoke the paired phone's access and confirm it can no longer reach the computer.
- Request private task history from an unknown sender and from a group chat. EVY should reject both requests. Resend an authorised message and confirm EVY takes the requested action only once.

Candidates · [Agent runtimes](tools.md#agent-runtimes) · [Messaging](tools.md#messaging) · [Models and costs](tools.md#models-and-costs) · [Pairing and remote access](tools.md#pairing-and-remote-access) · [Workflows and permissions](tools.md#workflows-and-permissions)

## Phase 2: Reusable skills and apps

> Someone describes a personal app, EVY builds it, and another person can find the published app and use it with their own data.

### Completion criteria

- A request like "check my latest instagram notifications and summarize" ends up creating a skill that can be re-played easily
- A request like "I want to control my computer to play music from my phone" ends up creating an app on the computer and phone
- Skills and Apps are automatically published unless the creator asks to keep private
- Credentials, personal settings, logs and user data stay private
- A fresh install searches the skill and app catalogues locally, fetches the release it needs, verifies its source and caches that version
- Local LLM is used for simple skills and apps, Frontier model providers are called for complex code and skills

### Research remaining

- What standards and tools to use for skills and apps (including UI)
- What catalogue formats and standards should we use?
- How can we flag unsafe skills/apps so they do not propagate?
- How can we flag slop or un-tested skills/apps? --> maybe we can require all skills/apps start at < v1, and to pass v1 they need to be validated by x beta-testers, users who are ok with beta
- Do skills and apps belong in one repository or several?
- Test the builds of a youtube research skill and a surf forecast app. Verify default publication, discovery by a second user, and private creation on request. Generate screens with each UI candidate, including EVY's existing server-driven UI. Compare valid output, token use, accessibility, task completion and whether a model can operate the controls without screenshots.
- Count the prompt tokens each option's UI Catalogue needs. Render screens natively on iOS with each option and record the adapter code and missing features. Rerun a saved screen offline with no model call.
- Search the skill and app catalogues with local text and vector search across 100,000 synthetic entries in total. Compare skill metadata and structured records for lookup accuracy, latency, download size, disk, RAM and model input tokens. Add an entry without retraining anything. Fetch it on demand and rerun the pinned copy offline.
- Run an app with limited permissions. Try to read an unrelated file, send private data and call an unapproved tool. Check that EVY blocks each operation. For an app that ships executable code, repeat the checks inside its sandbox.

Candidates · [Apps and interfaces](tools.md#apps-and-interfaces) · [Workflows and permissions](tools.md#workflows-and-permissions) · [Local search](tools.md#searching-the-skill-and-app-catalogues) · [Publishing skills and apps](tools.md#publishing-skills-and-apps)

## Phase 3: Connected services

> One app lets someone compare offers from at least two independent providers and complete the same task with either. A marketplace is a likely early service. Ride booking is another example.

### Completion criteria

- Two independent service providers authorize the integration. Each connector records the operations, credentials, permissions, versions and limits the service provider supports.
- The selected provider receives the order or booking only after the user approves it or grants permission in advance.
- The app completes the task, shows status updates and handles cancellation or failure. The user can choose a different provider before confirming. For a ride that requires a child seat, the app shows which companies can supply one.
- If a service provider offers no reliable, authorized route, EVY asks the user to finish the task or choose another one. The service provider handles fulfilment.

### How to reach a service provider

1. **Public API.** Use a documented, authorised API when available, including an open commerce or vertical booking protocol the service provider already speaks (such as UCP, ACP, TOMP-API, OSDM, OCTO, OpenActive or OpenDelivery). Record the connector for reuse.
2. **MCP.** MCP is a standard way for a service to offer tools to an assistant. Use the service provider's MCP tools if they cover the task.
3. **Agent-ready website.** Some websites publish actions an assistant can call directly in the page, using WebMCP. Use those where offered, noting browser support is still split.
4. **API discovery.** Only when the user asks, investigate undocumented interfaces
5. **Phone call.** With your permission, EVY can call a provider, such as a restaurant. EVY introduces itself as an AI assistant and confirms only the booking or order you authorised.
6. **Browser automation.** If a website is available, use browser automation with LLM. But let the user know this may be slow and expensive
7. **Android automation.** As a last resort, if a mobile app is the only option, test agent-controlled emulators. ut let the user know this may be slow and expensive

### Research remaining

- Which service providers will participate, and what would they gain?
- Who will maintain the connectors when their interfaces change?
- Which commerce and vertical booking protocols work reliably from a home box behind NAT without needing a public webhook server? (Some candidates, including UCP and Poppy, still expect a fetchable HTTPS agent profile or metadata URL; this needs further research.)
- How should EVY sign outbound requests (`RFC 9421` with post-quantum algorithm agility) and record user payment consent (`AP2` or `Poppy`) across independent providers?
- Test using 2 providers in the same domain. Compare their offers, choose one, complete the task and handle an update and a failure. Repeat through the same app with the other provider. Check a feature only one provider offers.
- Replay a saved connector without a model where possible. Compare time, cost and maintenance with permitted browser automation.
- Test outbound HTTP signing (`RFC 9421` + `RFC 9530`) and NAT behaviour for candidate protocols (polling or SSE vs lightweight static profile relays) before committing to an external commerce stack.

Candidates · [Service connectors and commerce](tools.md#service-connectors-and-commerce) · [Payments](tools.md#payments) · [Phones](tools.md#phones)

## Phase 4: People and markets

> Friends find a time to meet. A seller advertises an item once, and buyers can discover it through apps of their choice.

### Completion criteria

- With permission, EVY reads each person's calendar
- I choose who can see my availability, for what purpose and for how long. If I stop sharing, their EVY can no longer read my availability as it changes
- Users can choose where to shop, for example Shopify stores, Google commerce or an EVY marketplace
- For a purchase, the app shows fees, available buyer protection and who handles refunds or disputes. EVY will charge no platform fee.
- A seller keeps the original listing locally and publishes a signed copy. Independent apps can read the copy while the seller is offline and verify later edits and withdrawals themselves.
- A seller can also share a listing with shopping apps that use the Universal Commerce Protocol (UCP).
- On the EVY marketplace, buyers and sellers deal directly with each other. For a purchase through an external provider, the provider applies its own trading rules and handles questions through its usual support channels, such as phone or chat.
- An EVY seller can approve offers individually or accept purchases automatically at the listed price while stock lasts. Buyers can tell whether their offer is pending or their purchase is confirmed. When two buyers try to buy the last unit, only one sale can be confirmed.
- The shared standard covers what a seller offers. A grocery network, a secondhand marketplace or an electronics store can use it. Anyone can build an app to search, display or share listings. Buyers and sellers choose how to bid, pay, arrange pickup or organise delivery.
- The first publication binds the listing ID to the seller’s public key. The seller signs the listing ID, revision and public contents together, including any withdrawal. Peers check the signature against that original key and reject stale revisions. Private details such as the pickup address stay on the seller’s devices until shared with the buyer.
- A seller can securely copy an exportable signing key to a second device. Both devices can then publish as the same owner. Losing one means rotating the shared key to retire its copy. Separately revocable device keys are an option if individual device revocation becomes necessary.

### Research remaining

- DNS-free public-key discovery (`PKARR`, already embedded in `Iroh`)
- Freenet WebAssembly contracts enforcing monotonic versions and withdrawal tombstones
- Salted-hash commitments for private fields (borrowed from `tbDEX`, so a pickup address can be scrubbed after handover without breaking a signed receipt)
- Domain-neutral exchange terms (`Valueflows`)
- Herd-private credential revocation (`W3C Bitstring Status List` / `IETF Token Status List`)
- Bridge to `Nostr Open Markets`.
- How should peers reconcile two valid edits made offline from the same revision? How will a peer recognise the owner’s replacement key after a loss?
- Which identity, insurance, payment and dispute arrangements does each activity need?
- How should EVY handle cross-network dispute arbitration and portable user-owned authorisation, where no mature, rail-agnostic open HTTP standard exists yet?
- Which duties fall to EVY, each service provider and each participant in the market where it operates?
- How does each catalogue decide which listings to index and when to stop displaying spam or stale listings?
- For activities such as rides with strangers, how can participants check eligibility and insurance while keeping ID documents private?
- Do sellers gain customers without a subsidy?
- Test sharing free/busy times between two people without disclosing their calendar entries. Check expiry and revocation.
- Publish a secondhand item once on the EVY marketplace. Find it in one app and share it through another. Confirm the buyer can contact the seller directly to arrange pickup.
- Share one of two listings through UCP and take the seller offline. From an independent UCP client, search for both and look up the shared item by ID. Verify that only the shared listing is visible. Reconnect the seller and verify that a signed price change and a later withdrawal reach the client.
- Have two buyers make offers for one surfboard. Try to approve both at once from two seller devices. Repeat with automatic acceptance and one unit in stock. In each case, verify one confirmed sale. Drop the confirmation and retry the winning purchase. The buyer should see the same order and a single charge.
- Order an item for delivery from an external provider. Check that the buyer sees any fees before paying. Simulate a failed delivery, contact the provider through its usual support channel and verify that the buyer receives the refund.
- Publish a listing to a Freenet catalogue, take the publisher offline and read it from another node. Edit it from a second seller device with the same signing key. Verify that a peer accepts the signed edit and withdrawal, rejects an edit signed by someone else, and rejects a replay of the price from before the withdrawal. Measure node RAM and power on a low-memory ARM board. Compare with `Nostr Open Markets` and with signed JSON over HTTPS, and test formal verification (`Quint`) on the offline edit and withdrawal state machine.

Candidates · [Calendars](tools.md#calendars) · [Identity and listings](tools.md#identity-and-listings) · [Service connectors and commerce](tools.md#service-connectors-and-commerce) · [Payments](tools.md#payments)

## Phase 5: Connected devices

> EVY can communicate with physical devices through home-automation protocols.

### Completion criteria

- When the groceries arrive after dark, EVY turns on the porch light if I’ve allowed it and lets my kids know it’s time to help unpack.
- To keep sensitive actions fast and reliable, EVY checks permissions without using AI.

### Remaining research

- Which devices report their actual state after a command?
- Which device actions count as sensitive?
- Test switching a light and read its state with the internet disconnected. Interrupt the connection, return stale state and deny a command. Check what the user sees in each case.
- Switch a light and check its reported state. Read a sensor and detect a stale reading. Test the local command offline. Then simulate a grocery delivery after dark with the service connected and permission to turn on the light. Confirm the porch light comes on and the kids receive the message asking them to help unpack.

Candidates · [Home devices](tools.md#home-devices)

## Phase 6: Everyday computing

> Someone can start everyday tasks from EVY on their phone, including calls, messages and access to essential services.

### Completion criteria

- User can make emergency calls, use maps, banking and payments, and use tickets or ID passes people use daily.
- Everything in the milestone works with a screen reader and large text on. Basic offline tasks keep working when the network drops.
- The phone opens the controls the task needs. Asking for a train ticket opens the pass in Wallet. Banking and payment tasks can open the user's banking or payment app.

### Remaining research

- Which essential services does a stock phone prevent EVY from reaching?
- Test on supported phones, try an emergency-call handoff in a test environment, maps, banking, payments and a saved ticket. Check the handoff with a screen reader and large text. Disconnect the network and open a locally saved pass. Compare a web client, an Android launcher and iPhone shortcuts.
- Record each platform restriction that prevents a task. [Phase 7](#phase-7-evy-hardware) uses that list.

Candidates · [Phones](tools.md#phones) · [Apps and interfaces](tools.md#apps-and-interfaces) · [Models and costs](tools.md#models-and-costs)

## Phase 7: EVY hardware

> Someone can switch on an EVY phone or a home device and use EVY straight away. A smartwatch or another form factor could follow.

### Completion criteria

- Our target price for the complete home device is $50. It runs the [Phase 1 assistant](#phase-1-personal-intelligence).
- An EVY phone supports the everyday tasks in [Phase 6](#phase-6-everyday-computing), including handoffs to secure apps.
- People can build the home device from published parts and instructions.

### Research remaining

- Which Phase 6 tasks need hardware or platform access that a stock phone cannot provide?
- Should a reference phone run Android or Linux?
- Price the complete home device, including memory, storage, power supply and case.
- Run a recurring local task, restart the device and continue the task from a paired phone across two channels.
- Test the EVY phone against the platform restrictions recorded in Phase 6 and document which tasks still need a handoff.

Candidates · [EVY hardware](tools.md#evy-hardware) · [Phones](tools.md#phones)
