[Vision](vision.md) · **Roadmap** · [Tools and protocols](tools.md)

# Roadmap

| Term | Meaning |
| --- | --- |
| **Skill** | Instructions for carrying out a task, including code and simply UI. |
| **App** | A screen and the logic behind it. A person can use an app without an LLM. |
| **Connector** | The piece that talks to one service provider, such as one ride company. |
| **Service provider** | A shop, driver or other business that fulfils a request. |
| **Model provider** | A company that runs an AI model on its own servers. |
| **Marketplace** | A group of buyers and sellers with its own rules. |
| **Agent runtime** | Pi or Hermes, running the assistant with its own models, tools, channels and history. EVY applies the same access and action checks to both. |

## Phase 1: Personal intelligence

> Someone uses EVY on a phone or computer. Tasks can continue across devices, run on a schedule and use programs, websites and APIs available to the runtime. A local model handles simple tasks, and users can connect external model providers for complex ones.

### Completion criteria

A user can

- install EVY on a phone or computer in one click, and pair another device
- link two channels of their choice (Whatsapp and Email)
- get tasks done like summarize emails, check flight schedules, quiz the user for a test, design presentation, research
- use ordinary tools without prompts, remember or revoke access to sensitive information, and review each consequential action before it happens, except during a [repair the user approves](phase_1.md#when-evy-needs-a-repair)
- get a simple task done offline on the device’s local model, from first launch on a device that ships with EVY or after installation on a computer or phone where the user downloads EVY
- schedule recurring tasks
- use a connected calendar or notes account in a task
- switch to Hermes by asking for it, and have EVY download, configure and start it
- see the selected provider and reported costs through the runtime or its provider integration

[User experience](phase_1.md) · [Technical capabilities](phase_1_specs.md)

## Phase 2: Reusable skills and apps

> Someone describes a personal app, EVY builds it, and another person can find the published app and use it with their own data.

### Completion criteria

- [Repair security](phase_2.md#repair-security) limits the access granted by a single repair approval
- A request like "check my latest instagram notifications and summarize" ends up creating a skill that can be re-played easily
- A request like "I want to control my computer to play music from my phone" ends up creating an app on the computer and phone
- Skills and Apps are automatically published unless the creator asks to keep private
- Published releases exclude credentials, personal settings, logs and user data
- A fresh install searches the skill and app catalogues locally, fetches the release it needs, verifies its source and caches that version
- The selected runtime's routing configuration uses a local model for simple tasks and a connected provider for more complex code and skills

[Research and notes](phase_2.md)

## Phase 3: Connected services

> One app lets someone compare offers from at least two independent providers and complete the same task with either. A marketplace is a likely early service. Ride booking is another example.

### Completion criteria

- Two independent service providers authorize the integration. Each connector records the operations, authentication requirements, versions and limits the service provider supports.
- The selected provider receives the order or booking when the user confirms their choice in the app.
- The app completes the task, shows status updates and handles cancellation or failure. The user can choose a different provider before confirming. For a ride that requires a child seat, the app shows which companies can supply one.
- If a service provider offers no reliable, authorized route, EVY asks the user to finish the task or choose another one. The service provider handles fulfilment.

[Research and notes](phase_3.md)

## Phase 4: People and markets

> Friends find a time to meet. A seller advertises an item once, and buyers can discover it through apps of their choice.

### Completion criteria

- Participants connect their own calendars to share availability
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

[Research and notes](phase_4.md)

## Phase 5: Connected devices

> EVY can communicate with physical devices through home-automation protocols.

### Completion criteria

- When the groceries arrive after dark, EVY turns on the porch light and lets my kids know it’s time to help unpack.

[Research and notes](phase_5.md)

## Phase 6: Everyday computing

> Someone can start everyday tasks from EVY on their phone, including calls, messages and access to essential services.

### Completion criteria

- User can make emergency calls, use maps, banking and payments, and use tickets or ID passes people use daily.
- Everything in the milestone works with a screen reader and large text on. Basic offline tasks keep working when the network drops.
- The phone opens the controls the task needs. Asking for a train ticket opens the pass in Wallet. Banking and payment tasks can open the user's banking or payment app.

[Research and notes](phase_6.md)

## Phase 7: EVY hardware

> Someone can switch on an EVY phone or a home device and use EVY straight away. A smartwatch or another form factor could follow.

### Completion criteria

- Our target price for the complete home device is $50. It runs the [Phase 1 assistant](#phase-1-personal-intelligence).
- An EVY phone supports the everyday tasks in [Phase 6](#phase-6-everyday-computing), including handoffs to secure apps.
- People can build the home device from published parts and instructions.

[Research and notes](phase_7.md)
