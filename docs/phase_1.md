[Vision](vision.md) · [Roadmap](roadmap.md) · [Tools and protocols](tools.md)

# Phase 1: Personal intelligence

See [Completion criteria](roadmap.md#phase-1-personal-intelligence) in the roadmap.  
See [Technical capabilities](phase_1_specs.md) for full breakdown of deliverables.

These scenarios assume I am on my own computer, where EVY can use the browser and apps I am already signed in to. Where a new device or phone differs, it is noted under the scenario.

EVY works while it is open. When I close EVY on a device, its channel connections pause. My schedules can still run on another open device.

### Install and first conversation

- **My device comes with EVY.** I can start chatting the first time I turn it on, even offline. Ollama, the local model, Pi and the classifier are already installed. I can download more models or install another agent later.
- **I download EVY on my computer or phone.** I start the installation with one click. EVY uses the same internet connection to download and install any missing parts. I can type while it finishes.

Either way, I can use EVY without creating an account or pairing another device. Once installation is complete, I can ask EVY to summarise a paragraph offline and watch it reply, including what it did to get the answer.

### When EVY asks me

These rules apply to ordinary tasks. [Repairs I approve](#when-evy-needs-a-repair) are the Phase 1 exception.

If I ask EVY to reserve a restaurant with my credit card, it shows me the payment details. I tap **Pay** and confirm with my fingerprint, face, passkey or device password. That covers one payment.

I can explain the project I'm working on and then ask EVY to buy a Figma subscription. EVY [checks what I asked for](phase_1_specs.md#intent-extraction). If I already chose a plan and billing period, it shows me that choice before asking me to confirm the payment. If I left the choice open, it asks which subscription I want.

I confirm the same way before EVY deletes a lot of files or gives someone access to one of my accounts. I confirm in EVY, even if I asked on WhatsApp or by email. If I can't confirm, I finish that step myself.

When EVY proposes archiving my entire inbox, it asks for approval. If I choose to remember it, EVY saves it for that account for 30 days by default. Reading my mail is a separate permission. I can withdraw either grant at any time.

EVY asks before it reads my banking or uses my passwords, whichever way it gets there. In Phase 1 EVY works in my own browser, files and commands, and these are not yet walled off, so it can miss a case. Stronger protection comes in [Phase 2](phase_2.md).

### When EVY needs a repair

If a required part breaks, EVY pauses my task. If it needs an agent to fix the problem, it explains what went wrong and asks me once. Choosing **Fix it** gives the agent full access under my account for that repair. It can read sensitive information, take high-risk actions and change EVY’s own tool checks without another prompt or device verification.

I can stop the repair at any time. Approval ends when the part passes its check, the repair ends or I quit EVY. EVY asks again if I reopen it during a repair or the part breaks again. My original task keeps its usual [permission rules](phase_1_specs.md#permissions).

If several things break together, EVY can download independent parts at the same time. It runs one agent repair at a time and asks separately for each part. If it cannot make progress, it tells me what is blocking it. If my saved chats won’t open, EVY uses a temporary chat to ask about repairing them. It preserves my permission history, including access I withdrew.

While EVY is starting or fixing something, my messages wait in order. During an ordinary task, EVY returns a message it cannot accept. If I’ve started another draft, it keeps both.

### Picking up interrupted work

If EVY stopped while sending an email, it checks whether the message went out before trying again. It skips a confirmed send. If it can’t tell, it explains that I might send a duplicate and lets me choose **Repeat action** or **Skip**. This works even after I reopen EVY or it has to rebuild the chat.

### Pair another device

I install EVY on a second device the same way:

| | Same Wi-Fi | Over the internet |
| --- | --- | --- |
| Trigger | EVY notices my other device nearby, or I mention "my computer is already connected". | I mention "my computer is already connected". |
| Action | A "Pair with new device" notification pops up on my first device. Tapping it shows a QR code to scan. | EVY asks me to open my first device and ask it to pair. That device then shows a QR code to scan. |
| If I say no | EVY stops and remembers not to ask again. | EVY stops. |

Once paired, on Wi-Fi or over the internet:

1. My second device shows the same conversations.
2. I can start a conversation on my computer and continue it on my phone, and the other way round — even if one device uses Pi and the other uses Hermes.
3. I can remove a device by asking for it.

### Running the model on another computer

I can run the model on my home server while using EVY on my laptop. My requests and relevant context go to the server. Pi or Hermes still runs on my laptop, where EVY checks each proposed action and asks for the same permissions as when the model runs on my laptop. If I ask EVY to pay for something, I still have to confirm the payment. If the server is unavailable, I can retry or change its address in Settings while the task is paused.

### Using another device as host

EVY detects the kind of device it is running on (plugged in, how powerful, server vs GUI, cellular data plan vs internet, etc)
When I ask EVY to do something, it may suggest to run that work on another device if it thinks it might be better (faster, more powerful, home internet, plugged in, etc).

Either paired host can ask the other to run a task. A device that only runs the client can ask either host. Phase 1 uses the same [Agent Client Protocol (ACP)](phase_1_specs.md#session-protocol) for those sessions and for each host’s connection to its local runtime.

### Link channels

I ask to message EVY on WhatsApp or by email. EVY finds my signed-in accounts and lets me choose which to link. Linking email lets EVY reply to me. Reading the rest of my inbox needs my permission.

Once linked:

1. EVY sends me a first message there, so I know where to find it.
2. I can send messages to EVY on WhatsApp or email, even when EVY is closed on all my devices.
3. EVY answers when I open it again on the device I linked.
4. EVY only answers me. Other senders and group chats never see my conversations.
5. I unlink WhatsApp or email by asking for it. The other keeps working.
6. I can move WhatsApp to another device by linking the same number there. The new connection replaces the old one.

On a new device or phone, or sometimes on my computer, EVY has no signed-in accounts to find. It shows me a code to scan, or a button to tap when WhatsApp is on the same phone, and asks for my email address, and my password if needed.

### Get tasks done

| I ask | What happens |
| --- | --- |
| "Summarise the emails I got today." | EVY summarises my inbox and highlights messages that need a reply. |
| "Is the 6pm flight to Melbourne on time?" | It looks up the schedule on the web and replies with times and the source. |
| "Quiz me on chapter 4 for my biology test." | It asks one question at a time, marks each answer and keeps the score wherever I answer from. |
| "Make a five-slide presentation about our surf trip." | It produces a presentation I can open or receive as an attachment. |
| "Research the best e-bikes under $2,000." | It searches, reads several sources and replies with a comparison and links. |

EVY works in Chrome or Edge, signed in as me. The first time a task needs my browser, EVY downloads browser support and shows me the one step my browser needs. If neither browser is installed, EVY offers to install Chrome. I can decline and keep using EVY for other tasks, including commands and files.

### Schedule recurring tasks

1. I say "Quiz me every Sunday at 9am on my biology class."
2. Each Sunday the quiz runs on whichever device has EVY open and online at 9am. If several are available, EVY uses the most capable one.
3. I list, pause or remove schedules by asking: "what have you got scheduled?", "pause the Sunday quiz", "stop the Sunday quiz".
4. If EVY was closed on all my devices at 9am, it asks me if I still want the quiz when I next open it.
5. If a task needs my approval, EVY waits or tells me what it left undone.

### Use a calendar or notes account

1. I ask for something that needs my calendar or notes, like "What's on Thursday?", or say "connect my calendar".
2. EVY finds my signed-in account and asks for the access it needs.
3. I can let EVY remember that choice for later requests and scheduled tasks, like adding my quiz score to my study notes.
4. I disconnect an account by asking for it.

On a new device or phone, EVY opens the service's sign-in first. I sign in once, with nothing to copy or paste, and EVY picks my request back up.

### Installing and updating programs

EVY uses the copies of Ollama, Pi and Hermes I already have. When it needs a missing program, it installs the latest official release. If an update breaks compatibility, EVY tells me which version it replaced and tries the last version that worked on my computer, then the version tested with EVY.

EVY reinstalls a broken program automatically only if it installed that copy. It can roll back an incompatible version I installed myself. If adjusting Ollama’s context requires a restart, EVY asks first. If I decline or a restart wouldn’t help, it creates a separate model copy.

EVY can replace a model it installed. If I installed or changed the model, EVY tries a separate replacement first and asks before deleting or overwriting mine.

### Keeping my settings

EVY keeps my preferences, including changes I make directly in its Pi and Hermes profiles. Restarting, switching agents, updating or repairing EVY leaves those changes in place. If one setting needs fixing, EVY keeps my other settings. It leaves my separate Pi and Hermes profiles alone.

### Switch runtime

1. I say "I heard about this cool Hermes agent I could use, can you switch?", in EVY, on WhatsApp or by email.
2. EVY keeps answering while Hermes downloads and sets itself up. I see the progress in the conversation.
3. From then on Hermes answers, including after I close and reopen EVY.
4. My schedules keep running and my conversations carry on without starting over. My account connections and runtime-specific settings stay in Pi, so I can use them again when I switch back.
5. WhatsApp and email need linking again after a switch. EVY tells me and takes me through it.

For example, I tell EVY my ferry booking code while running Pi, then switch to Hermes (or pick up on another device running Hermes) and ask "What was my ferry booking code?". Hermes answers with the code straight away without me repeating it, and the same works going back from Hermes to Pi.

### See provider and costs

1. I ask "which model are you using?", "what did that cost?" or "what have I spent this month?"
2. EVY names the AI model and provider.
3. When I pay per use, it gives an estimate in dollars for a task, today, this week or this month.
4. When a task ran on my device's own model, it says the task was free.

### GUI

Everything above happens in conversation. **Settings** is a small fallback with two entries, Agent runtime and **Configure**. It helps when I

- want to check at a glance what is set up: which agent is active, where I can message EVY, my connected accounts, the model in use and what I have spent.
- want to review or revoke access in **Configure**.
- prefer tapping to typing for a one-off change, like switching to Hermes or signing in to my calendar.
