# Dev notes

How EVY works under the hood, and how its checks run. [README](../README.md) covers running it from source.

## How EVY installs Ollama

EVY uses the Ollama this computer has. A server that already answers is used as it is. Otherwise EVY looks for the program on your `PATH` and in the usual places, and starts the first one it finds. If you set `EVY_OLLAMA`, EVY uses that program and no other, and says so when it is not there. Only when there is none does EVY install it, the way Ollama's makers do:

- **macOS:** EVY downloads `Ollama.app` from `ollama.com`, checks that Ollama's makers signed it, moves it to `/Applications`, sets its address with `launchctl setenv` and runs its server. It doesn't open the app, which would [ask for a password](upstream/ollama-app-asks-for-a-password.md) before its server runs, so Ollama's icon is in the menu bar only once you open it yourself. An administrator account needs no password. On any other account, macOS asks for an administrator's name and password for the move.
- **Linux:** EVY runs [one script](../config/install/evy-install-ollama.sh) as root through `pkexec`, so your desktop asks for your password once. The script installs `zstd` if it is missing, sets the address of the `ollama` service and runs `https://ollama.com/install.sh`. Without a desktop that can ask, EVY shows the command for you to run.

EVY never sees the password. If an install fails, a message in a chat says why, with **Try again**. If you close the password prompt, EVY says so in a chat and asks again only when you press **Ask me again**, also after you quit it. The [Tools panel](#the-tools-panel) says whether EVY installed Ollama or found it. With an `EVY_OLLAMA_URL` on another computer, EVY installs nothing.

## How EVY runs Pi and Hermes

EVY runs Pi and Hermes as ordinary programs on this computer. It looks for each program it needs and uses the copy it finds. What is missing, it installs with the official installer, at the latest release. No version is pinned, and EVY [keeps them up to date](#the-tools-panel).

| Program | Where EVY looks, after your `PATH` | When it is missing |
| --- | --- | --- |
| Node.js, for Pi and browser support | `~/.local/share/pi-node/current/bin`, Homebrew, `/usr/local/bin`. It takes 22.19.0 or newer, with `npm` beside it | The newest long-term release from `nodejs.org`, checked against the sums published beside it, in `~/.local/share/pi-node` |
| Pi | `~/.pi/agent/bin`, `~/.local/bin`, Homebrew, `/usr/local/bin` | `https://pi.dev/install.sh`, in `~/.pi/agent` with a link in `~/.local/bin` |
| `pi-acp`, through which EVY speaks to Pi | `~/.local/bin`, Homebrew, `/usr/local/bin` | npm, in `~/.local` |
| Hermes | `~/.local/bin`, `~/.hermes/hermes-agent/.hermes/bin`, Homebrew, `/usr/local/bin` | `https://hermes-agent.nousresearch.com/install.sh`, in `~/.hermes/hermes-agent` with its commands in `~/.local/bin`. It needs Git, takes about 10 minutes and its dependencies up to 4 more, downloads about 860 MB and uses about 3 GB |
| `chrome-devtools-mcp`, for [the browser](#permissions) | `~/.local/bin`, Homebrew, `/usr/local/bin` | npm, in `~/.local` |

To choose a copy yourself, set `EVY_PI`, `EVY_PI_ACP` or `EVY_HERMES` to its path. EVY then uses that program and no other, and says so when it does not run. The installs are described in [`config/install/`](../config/install/). If one fails, a message in a chat says why, with **Try again**.

**Your own files.** Each runtime keeps its profile, sessions and workspace in EVY's data directory. The programs go to `~/.pi`, `~/.hermes` and `~/.local`, as their makers install them. EVY never reads or changes your own settings, sessions or profiles there, nor your npm settings. Hermes' own Python and tools go to `~/.local/share/evy-hermes`, so that its installer does not touch your profiles in `~/.hermes`: keep that folder while you use this Hermes. When something that does not run is in the place of a program, EVY says so and leaves it to you: it removes only what it installed itself. Hermes' installer runs as its makers ship it, with your home folder: it adds a line to your shell's files (such as `~/.zshrc`) that puts `~/.local/bin` on your `PATH`; it has [no option to leave that out](upstream/hermes-installer-shell-files.md). EVY starts each runtime with a short list of environment variables, such as `PATH`, the locale and proxy settings, so the API keys and tokens in your shell don't reach it. The runtimes reach EVY's tool server on `127.0.0.1` only.

**Hermes' dependencies.** Hermes keeps a set of dependencies for each profile folder, so EVY has Hermes install one in EVY's data directory before its first start, and again when the version of Hermes changes. It takes about 20 seconds and 500 MB.

**What a version can do.** EVY knows from the version it finds which features it can use. The table is `features` in [`config/contracts/runtimes.json`](../config/contracts/runtimes.json):

| Feature | Pi, from `pi-acp` | Hermes, from |
| --- | --- | --- |
| Reopen a chat (required) | 0.0.9 | 0.9.0 |
| Close a session EVY no longer needs | 0.0.36 | 1.0.8 |
| Correct a task while it runs | 0.0.36 | No release yet |

An older copy runs without what it lacks: a Hermes before 1.0.8 never closes a session. One that cannot reopen a chat, such as a Hermes before 0.9.0, does not start, and the status line names the program, its version and the version EVY needs. EVY installs its own copy again once. It does not do that to a copy you installed: update it, in the [Tools panel](#the-tools-panel) or yourself, or remove it so that EVY can install one. The debug panel (⌘D) shows each version found and what EVY uses of it.

**When a new release does not work.** An update that fails its check, or on which the agent does not work, goes back to the version before it. A release that EVY has no earlier version of stays: EVY installs its own copy again once, and then runs on the other agent until yours works. If neither works, a message says why. Install a version that works yourself, point `EVY_PI`, `EVY_PI_ACP` or `EVY_HERMES` at it and restart EVY. Node.js and the browser server have no variable: put yours first on your `PATH`.

To stop a runtime, EVY asks its whole process group to quit, then ends it after a timeout. If EVY crashed, its next start ends what the last run left behind. It checks a recorded process's start time first, so it never signals an unrelated program that reused the process ID.

## Pi's MCP servers

Pi reaches EVY's schedule tools and [the browser](#permissions) through [`pi-mcp-adapter`](https://www.npmjs.com/package/pi-mcp-adapter), an npm extension of Pi. Pi's own MCP client is off. EVY installs the adapter before Pi's first start, in `runtimes/pi/mcp-adapter` of the data directory: 41 npm packages and about 84 MB, at the versions in [`package-lock.json`](../runtimes/pi/mcp-adapter/package-lock.json) and without their install scripts. It took 29 seconds on 28 December 2026. EVY installs it again when the lock file changes or the folder is gone. When that fails, Pi does not start and a message says why, with **Try again**.

**A server of your own.** Add it to `mcpServers` in `runtimes/pi/home/agent/mcp-adapter.json` of the data directory, with `"directTools": true` or a list of its tools. EVY leaves it there. EVY sets the keys in [its template](../config/runtimes/pi/mcp-adapter.json) at each start, and takes the `mcp` tool of the adapter away from the model, so a server without `directTools` is of no use. The adapter reads no other file: a server you added to `mcp.json` in the same folder stays in that file, and Pi no longer uses it until you move it.

**Names.** A tool is `mcp__<server>__<tool>` to the model, as in Hermes. For that, a server's name in the file has `_` for each `-`, and one more `_` at its end: `evy-schedule` is `evy_schedule_`. [Why](upstream/pi-mcp-adapter.md), with the other limits of the adapter that EVY works around.

**Updates.** The Tools panel does not update the adapter. To move it to another version, change it in [`package.json`](../runtimes/pi/mcp-adapter/package.json), run `npm install --package-lock-only --ignore-scripts --legacy-peer-deps` in a copy of that folder, copy the lock file back, and run the live tests of Pi. `npm audit` found nothing in it on 28 December 2026; the audit in `scripts/check.sh` does not look at it.

## Your Google account

Connect it in the **Tools** panel. Google's page opens in your browser, and EVY keeps the sign-in in the macOS Keychain or the Linux Secret Service. There is one account: connecting another replaces it. After connecting or removing it, EVY starts the running agent again, once no task runs. The other agent has the change at its next start. A task that runs while you connect another account can use neither: EVY refuses its requests until the agent has started again. If the Keychain was locked when EVY started, EVY reads it again once in each task that needs the account. While it is connected, Pi and Hermes have the 11 tools of [`config/google.json`](../config/google.json) from Google's own MCP servers for Gmail and Calendar. Their requests go through EVY, which adds a fresh access token and passes the replies back unchanged.

**The client.** EVY needs an OAuth client of Google's to sign you in. EVY has none of its own yet (`client` in `config/google.json` is empty), so name a client file: `EVY_GOOGLE_CLIENT=~/Desktop/client.json cargo run -p evy-desktop`. Without a client the panel shows nothing about Google. To make one, in the Google Cloud console:

1. Under APIs, turn on Gmail, Google Calendar and the MCP service of each.
2. Make an OAuth client of the type **Desktop app**, and tick **Use this client for an AI-powered agent**.
3. Allow the scopes `gmail.readonly`, `gmail.compose`, `gmail.modify`, `calendar.calendarlist.readonly` and `calendar.events`.
4. While the app is in testing, add your address as a test user. Then download the client file.

While Google lists the app as in testing, a sign-in ends after 7 days. EVY then says so, and you connect the account again.

**What EVY asks.** Connecting the account is the permission for everything that stays with you. The [step checker](#permissions) has no say in these tools, and no answer is remembered.

| Step | EVY |
| --- | --- |
| Read, search, draft or label; add or change an event without guests in your main calendar; an email to yourself | does it |
| Send an email, invite somebody, answer an invitation, change an event with guests, use another calendar than your main one | does it when your message asked for that and names everyone it reaches. Otherwise asks, and shows who gets it and the whole text |
| Delete an email or an event | does it when your message asked for that and names the item by its subject, sender or title, and for an event the right day if you say one. Otherwise asks, and shows which one |
| Delete every one of an event that repeats, or change every one of an event with guests | asks |
| Send a draft by its id or an attachment, use the label `TRASH` or `SPAM`, make an event public, or anything else EVY can't show or doesn't know | refuses, and tells the agent why |
| An id Google didn't list since the agent started, or of an event that changed since, unless Google's answer to the change shows the event | refuses, and tells the agent to search first |
| Something you said not to do | refuses |

A name counts when it is in the address or is the name Google lists for it, and fits one person only. It must be the name of somebody you address: "Email Ana that Ben is late" names Ana. A request covers one step: a second email asks. One about an email covers no invitation, and one about an invitation covers no email. Only your own message counts, never the text of an email or words you quote. In a scheduled task a step that would ask waits for the question's time and then doesn't run.

**Google's own question.** Before many of these steps Google asks the agent "Allow once?". EVY has decided by then, so it answers "allow once" for a call it allowed, once for each call, and declines any other. It never picks an answer that lasts, such as "Always allow". If Google offers no "Allow once" that EVY knows, you see the question and can only decline it. The words EVY looks for are `server_questions` in [`tool-facts.json`](../config/contracts/tool-facts.json).

- **Pi** asks in three steps (continue, choose, submit), which EVY answers as one.
- **Hermes** offers at most 4 choices. For more it wants text, so EVY tells Hermes that it can fill in a form (`elicitation.form` in ACP) and writes Google's value `ALLOW_ONCE`. EVY still skips every other question that wants text.
- **Two calls at once.** Neither agent says which call a question is about. EVY gives one answer for each call it allowed, in order. Google ties each answer to the arguments of its call, so nothing runs that EVY didn't allow.

**Limits.**

- "Email Bob" also fits `bob@somewhere-else.com`, if the agent picks that address and Google listed no other Bob.
- The name that Google lists for an address was chosen by whoever wrote the email.
- EVY asks when it can't tell a name from the text: write "Tell Ana that lunch is ready", not "Tell Ana lunch is ready". It also asks for a name in quotes.
- To delete an event you can say its day: "5 January", "today", "tomorrow", "Tuesday" or "next Tuesday". "Next Tuesday" may be the coming one or the one in the week after, so EVY asks when Google listed the event on both, and for an event that repeats. It also asks when you give only a day and no title, or a time.
- EVY also asks when a request names one person and says "her" or "him" for another, such as "Invite her and Ben".
- To answer an invitation without a question, name who invited you and say that it is an invitation, or "accept" or "decline".
- A command that the agent runs could read this launch's token and use the account during a task. Commands are not isolated until [Phase 2](architecture.html#native-tools).
- Google allows 5,000 requests a day for each of the two services.

## The Tools panel

**Tools** in the sidebar (⌘T, Ctrl+T on Linux) lists Ollama (when it runs on this computer), Node.js, Pi, `pi-acp`, Hermes, the browser server and the step checker's library: what each is for, its version, whether EVY installed it or found it, and whether there is a newer one.

- **Updates.** EVY looks for new versions a minute after it starts, then every six hours, and when you press **Check now**. It then updates every tool it can, also a copy it only found, except an Ollama it did not install: an update would end its servers. That can ask for an administrator's password.
- **When.** An update EVY begins by itself waits until no reply, switch, fix or other install runs and no task waits for me. If the agent or Ollama runs from the tool, EVY stops it and starts it again afterwards. A message you send in between waits, and goes out once the agent is back.
- **The agent not in use.** EVY updates it by itself once it uses it. Until then the panel says that the update waits, and **Update** makes it now.
- **When an update fails.** EVY goes back to the version that was there, also when only the agent does not work on the new one, and the panel says what failed. It doesn't try that version again by itself: press **Update** to try it, or wait for the next one. After a closed password prompt, EVY asks again only when you press **Update**, or **Ask me again** in its message, also after you quit it.
- **What EVY can't update.** It updates a copy that is where the official installer puts it, and a Node.js from Homebrew. For any other copy, and for one that `EVY_OLLAMA`, `EVY_PI`, `EVY_PI_ACP` or `EVY_HERMES` names, the panel says that there is a newer version and leaves the update to you. The step checker's library has no update: the models packaged with EVY work with one version of it, and EVY takes no other.
- **Install and Remove.** You can install a tool that is missing and that EVY doesn't use now, such as Hermes while Pi runs. **Remove** is there only for a copy EVY installed and doesn't use now, and asks you to confirm.

## Ollama on Linux

The Ollama EVY installs runs as the system service `ollama`, with its address in `/etc/systemd/system/ollama.service.d/evy.conf`.

## EVY's copy of the model

EVY and new agent profiles call EVY's own copy of the model, `evy-qwen3.5:9b-mlx`, which has the context size in it: Pi cannot ask for one. EVY makes it with `POST /api/create` from the model it downloaded or found, on any Ollama of this computer, and it takes no extra disk space. EVY sets no context on Ollama itself. The settings `model_copies` and `model_downloads` in `evy.db` hold the name and digest of each model EVY made or downloaded. A model without a matching record is yours: EVY never makes or downloads one over it, and takes the next name (`evy-2-…`) when one of yours has the name of the copy.

## Another model, or one on another computer

**Change the model**, in the Tools panel and on the message about a model that is too slow or on another computer, takes an address and lists the models there. An address that isn't on this computer must be `https`, and EVY follows no redirect to another address. EVY proposes its default model for this computer, or else the one for another system. **Check and save** says what each profile names now; **Change** then runs the [full check](#the-parts-evy-needs) of the model. A model that fails it changes nothing.

When it passes, EVY writes both profiles, saves the pair as the setting `model_pair` in `evy.db`, and starts the agent again on a new session. A model on another computer then gets all that EVY, Pi and Hermes ask, which the form says. If one of these writes fails, EVY puts the profiles back. You can do this while a task waits because its model doesn't work: the task then starts again from your message. EVY refuses it while a task runs or while it is fixing the model: press **Stop** on that fix first.

`EVY_OLLAMA_URL` and `EVY_MODEL` win over the saved pair, and the panel shows a field one of them sets as fixed. EVY saves only a pair that works, so to go back to this computer, its Ollama has to run and have the model.

## The parts EVY needs

[`config/parts.json`](../config/parts.json) lists the parts EVY needs before anything goes out to an agent, how each is checked and what EVY does when one is missing or fails. A browser is not one of them. EVY checks them at every start and when something about them changes, and looks at them again while it runs. Until each check has passed, a message you send waits: the status line counts the checks, and a click on it lists the parts. When a part fails, the status line gives its name and the reason. The debug panel (⌘D) says more about each one, and **Check again** there runs a part's check again.

**The first start on a computer** has one message for everything EVY installs, from before it begins until "EVY is ready." It names only what is missing, and shows each install and download while it runs. **Stop** ends them all. The app opens its chat by itself, unless another chat is open or something is typed. A later start that finds a part missing has the usual message of a fix.

**The part that checks each step** is a program of its own, `evy-classifier`, beside EVY's, with a library that EVY downloads into its data folder the first time it starts. When it fails, EVY starts it again. If its library is missing or damaged, EVY then downloads the library again. A message in a chat says what EVY does and, when nothing helped, what it tried, with **Try again**. If the program is missing or of another build than EVY, or the packaged models are damaged, only an update of EVY helps, and the message says so.

**Ollama and its model.** When Ollama doesn't answer, EVY starts it, and installs it only when its program is gone. When the model is missing, EVY downloads it. When the model is there but doesn't work, EVY makes its own copy again, and downloads the model again only if EVY downloaded it in the first place. Each of these is a message with **Stop**, and a stopped download goes on where it was. A model that answers too slowly is left as it is: the message says how long it took and the limit. On another computer EVY installs and changes nothing.

**When your agent doesn't work** and EVY can't fix it, EVY changes to the other one, and installs it if it is missing. Your choice stays: a message and the header say which agent EVY runs on. A waiting task starts again there from your message and asks for every permission. EVY tries your agent again when it looks for new versions and when you press **Try Pi again**, and returns to it once it passes its check. To keep the other one, pick it in the header.

**When a part fails during a task,** the task waits. EVY stops the agent and what it was running, says in the chat what is wrong, and goes on by itself once the part works again. Messages you send wait behind the task, and **Stop** still ends it. The agent goes on in the same chat. When that chat can't be loaded, or you quit EVY meanwhile, the task starts again from your message and asks for every permission again: only what you remembered still counts. EVY doesn't let the agent repeat a change it already made with the same call. If a change may or may not have happened, EVY asks you to **Repeat it** or **Skip it**, for as long as you need. A scheduled task skips it and says so. Quitting ends a scheduled task.

**How long a check may take** is `checks` in [`config/timing.json`](../config/timing.json). A part that works answers far sooner, so a limit is only how long a broken part shows as being checked before EVY says it failed.

| Check | Slowest seen (Apple M4 Pro, 26 December 2026) | Limit |
| --- | --- | --- |
| Ollama answers | 3.5 ms | 1 s |
| The model loads | 2.95 s from cold | 3 min |
| It answers a plain question | 0.14 s | 5 s, which is what a page's naming gets |
| It reads a request | 12.2 s from cold | 30 s, which is what each message of yours gets |
| Claude Code starts and answers a plain question, when a layer or Pi's chat uses it | 2.9 s | 30 s, the time a reading of your request gets |
| A session opens on Pi and its hook attaches | 0.56 s | 10 s |
| A session opens on Hermes and its hook attaches | 2.19 s on a new profile | 10 s |

A computer that needs longer than this fails the check. Raise the limit there, and send the times.

**The model's check** first loads the model the way the agents do, however cold it is, and looks at the context Ollama gave it. Then it asks two questions with fixed texts: a plain one, and to read a request. EVY waits up to 90 seconds for an answer whose limit is over, to say how long it takes, and asks once more before it calls the model too slow. The model an agent's own profile names gets the same check without the request. EVY checks its model again when Ollama loaded it anew, but never while a task runs.

## Using Claude while you develop

EVY asks the local model everywhere. In a development build on your own computer, you can have Claude Sonnet 5.6 answer instead, for each use by itself. A release build shows no choice, and refuses to start with Claude chosen.

| Use | Variable | In `models.json` | What Claude gets | How it is reached |
|---|---|---|---|---|
| The chat, in Pi and Hermes | `EVY_CHAT_MODEL` | `chat` | The whole chat, with what the agent's tools return | Pi through Claude Code, Hermes by itself |
| Permissions: reading what you asked for, and naming a website | `EVY_PERMISSIONS_MODEL` | `permissions` | Your messages, and the site's address and title | `claude -p` |
| Steering: reading a message sent during a task | `EVY_STEERING_MODEL` | `steering` | The task and the message | `claude -p` |

**To choose**, open the **Tools** panel and pick **Local model** or **Claude** for each use, under **What answers**. EVY first makes sure that Claude answers there: for a chat in Pi it installs the extension Pi needs, and for one in Hermes it looks whether Hermes is signed in. If it does not, the panel says why and nothing changes. If it does, EVY saves the choice in `models.json` in the [data directory](../README.md#configuration) and follows it at once. For the chat it writes the profiles of both agents and starts the running one again. You cannot choose while a task runs.

You can also write `models.json` yourself while EVY is closed, with only the keys you want to change:

```json
{ "chat": "claude", "permissions": "claude", "steering": "claude" }
```

A variable wins over the file for one run, and the panel then shows which variable it is: `EVY_CHAT_MODEL=local cargo run -p evy-desktop`. `EVY_CLAUDE_MODEL`, or `claude_model` in the file, names another Claude model. The live tests and `model_benchmark` read the same variables and the file in the default data directory, or in `EVY_DATA_DIR`.

**To add a source**, give it a name in `Source` ([`answers.rs`](../crates/evy-contracts/src/answers.rs)), and an implementation of `Provider` and the part that has to work for it in [`engine/intent/provider.rs`](../crates/evy-host/src/engine/intent/provider.rs). For the chat, `runtime/profiles.rs` says what an agent's profile names for it. Permissions and steering do not go through an agent. Measured on 28 December 2026 with six questions: Pi on the local model gave a usable answer to two and ran over 45 s on three, where Ollama answered all six. Pi on Claude answered all six in 1.2 to 4.2 s, but it saves a transcript of each question in your Claude Code folder and cannot be held to the shape of the answer. `claude -p` does neither.

**Sign in.** EVY never reads, copies or stores a login.

- **`claude -p`** uses the Claude Code on your `PATH`, or the one `EVY_CLAUDE` names, as you are signed in to it.
- **Pi** uses that same login. It reaches Claude through [`pi-claude-bridge`](https://www.npmjs.com/package/pi-claude-bridge), a Pi extension that brings its own Claude Code. EVY passes on `CLAUDE_CONFIG_DIR` and `CLAUDE_CODE_OAUTH_TOKEN` when you set them, so the commands Pi runs can read that token too.
- **Hermes** has a login of its own in EVY's data directory, so you sign in once per data directory. EVY turns off that Hermes borrows the login of Claude Code, which it would refresh and so could sign you out there. When its own is missing, the status line gives the command to run: `HERMES_HOME=<data directory>/runtimes/hermes/data hermes -p evy auth add anthropic --type oauth`.

**The Pi extension.** EVY installs it the first time Pi chats with Claude, in `runtimes/pi/claude-bridge` of the data directory: 99 npm packages and about 350 MB, at the versions in [`package-lock.json`](../runtimes/pi/claude-bridge/package-lock.json) and without their install scripts. It runs with your Claude login. Pi stays the agent: it runs every tool, and EVY's hook checks each call first. EVY turns your Claude Code settings and hooks off for these chats. Claude Code saves a transcript of each chat in its own folder, under `projects/`, and EVY does not delete it.

**What it costs.** `claude -p` and Pi's chats count towards your plan's limits, the same ones Claude Code uses. Hermes says that a chat through it needs a Max plan with extra usage credits, billed per token. Look at your usage page after the first chat.

**What stays the same.** Ollama and the local model are still required, and CatBoost still scores every step. When Claude does not work, EVY says so and pauses the work that needs it until it works again: the local model never stands in. After you sign in, press **Try again**. When your choice for the chat changes, EVY writes the model to an agent's profile once, the next time that agent starts. A model you set in a profile yourself then stays.

Measured on 26 December 2026 with Sonnet 5.6 on the tuning cases: it named 35 of 36 websites as expected, with no bank or password page missed and no extra question, and read 42 of 42 steering messages. Half the answers took more than 2.1 s, and 95% came within 2.5 s. Reading requests is slower: half took more than 2.9 s, and 95% came within 3.7 s. Of 231 steps in 167 requests, 229 ended as expected, no "don't" was missed, and the other 2 asked a question that wasn't needed. It gave no permission to act that wasn't in the request, and 3 to look that weren't.

## Permissions

Pi and Hermes start with EVY's time and schedule tools and their [native file, command and browser tools](architecture.html#native-tools). `native_tools.pi` and `native_tools.hermes` in [config/host.json](../config/host.json) are `["files", "shell", "browser"]` by default.

**The runtime does the work and EVY decides.** Pi and Hermes run their own tools. Before each step, a small hook inside the runtime asks EVY whether it may run: an extension in Pi and a plugin in Hermes, both on the runtime's documented extension points. The hook tells EVY when a chat session starts, asks before every tool call, obeys the answer and tells EVY afterwards how the step ended. It knows no tool names, paths or rules, and it doesn't change how the runtime reads files, writes them or starts commands. EVY writes both hooks again every time a runtime starts.

- **A missing hook.** If EVY can't write a hook, the runtime doesn't start. If the hook doesn't load or doesn't report in for a chat within 10 seconds, EVY sends that chat nothing, stops the runtime and tells you. A runtime never runs without its hook.
- **A step EVY never checked.** If EVY sees the runtime run a step its hook didn't ask about, it stops the runtime and the reply and tells you. With Hermes the step may already have run by then.
- **Files.** A runtime runs each step exactly as the model wrote it. EVY works out which file a path leads to, and looks again just before it lets the step through: if the path now leads to another file, the step doesn't run. A file outside the workspace follows the same rules as one inside it, and EVY records that it was outside. File tools can't change EVY's own data folder, apart from the runtime's workspace, and EVY records each change it refused there. EVY refuses a path it can't tie to one file: an empty or padded path, a `file:` address, `~user`, a name with a character the runtime rewrites, a missing `..` or `.` and a broken link, and for a change also a file with a second name (a hard link) or one over 16 MB. On Hermes a file tool needs a full path, starting with `/`: EVY refuses a relative or `~` path, because it can't see which folder Hermes would start from, and tells the model to use the full path. On Pi, `~` is your home folder, and EVY refuses a path with `..` that could mean two different files.

**Commands** run on this computer as you, with your `HOME` and `PATH`. On Pi a command starts in the runtime's workspace. On Hermes it runs in the terminal's current folder, which starts in the workspace and which an earlier `cd` changes. EVY judges a command's words and doesn't know that folder. In Phase 1 nothing isolates them: a command can reach your files, the network, the runtime's own profile and credentials. On macOS a command can also read the key the runtime's hook uses to talk to EVY. EVY never asks just because something is a command. It asks only when what the command touches needs access or an action you haven't allowed, as it does for a file. EVY reads that from the command's words. When it can't tell, for example for a path outside the workspace or a pipe, the command runs and EVY records that it couldn't tell what the command touched. This check tells you what happened. It is not a barrier. [Isolating commands](architecture.html#native-tools) is Phase 2. **Stop** ends the command that is running. Something a command leaves running in the background, such as a web server started with `&` or a Hermes background command, keeps running so later steps can use it. EVY ends it when the runtime stops: when you switch runtimes, when you quit EVY, or the next time EVY starts after a crash. To recognise these processes, every command carries one extra variable, `EVY_COMMAND_MARK`. The variable is part of the environment both runtimes start with. On Pi, EVY also uses Pi's own `shellCommandPrefix` setting to take out Pi's variables, set your `PATH` and have the command's shell hold a small mark file open. It needs bash, and a command whose prefix fails doesn't run. Hermes puts its own folders in front of your `PATH`, and commands also see its `HERMES_*` variables. EVY never ends a process that doesn't carry the mark. A process that drops it is left running. On macOS so is one of the system's own programs, such as `sleep`, that a Hermes command detached from Hermes, because macOS hides its variables from EVY.

**Tools EVY doesn't know.** If you or the agent add a tool to a runtime, EVY asks you about every call of it, shows its name and arguments, and never saves the answer. A scheduled turn can't use such a tool. A tool of a group you leave out of `native_tools` is refused without a question.

**Long messages.** EVY takes a message of up to 32,768 bytes. The model must also read it before the first step runs, together with EVY's own instructions, so a message of more than about 14,000 characters can start a task that EVY stops at that step. Your text is then back in the box.

Scheduled turns can read files but not create or change them, and run no commands. During a chat, Pi and Hermes can read and create files silently. Editing or replacing an existing file asks you once, on both runtimes. Hermes also asks its own question about some edits and commands. EVY answers it for you only when it is about exactly the step EVY allowed; otherwise you see Hermes' question too. If the file changes while you decide, EVY refuses the change.

**What EVY can't see.** EVY looks at a file once more just before it lets a change through, but a file that changes after that is the runtime's to notice, and a new file can replace one that appeared in the meantime. The rule for EVY's data folder covers file tools only, so a command can still change the runtime, for example add a Pi extension or edit a profile. pi-acp's own `/export` and `/changelog` run with no tool call. Pi shows a refused step and a failed one the same way, so EVY notices an unchecked Pi step only when it completes. See [known limitations](architecture.html#permission-limits).

EVY's rules decide every step. Two helpers on this computer join them on every chat turn, and there is no setting to turn either one off:

- **The agent's own model** (`qwen3.5:9b-mlx` on macOS, `qwen3.5:9b` on Linux) reads what you asked for when a turn first uses a native tool, and the first time a step uses a website it names what the site is about from its address and title. A [matching request](architecture.html#intent) can spare you a question below high risk, and a matching "don't" or "I'll do it myself" refuses that step without asking. The step waits up to 30 seconds for your message to be read and up to 5 seconds for a site's name. Nothing is sent off this computer, unless you [chose Claude](#using-claude-while-you-develop) for it in a development build. Scheduled runs are never read.
- **A [permission classifier](architecture.html#classifier)**, four small CatBoost models packaged with EVY, looks at every file, command and browser step. It has no say in [your Google account](#your-google-account). It can add a question and never removes one. It never sees your words, a path, an address or a page's name.

**When one of them fails.** If the model is missing, too slow or gives an answer EVY can't check, EVY has your message read once more. If that fails too, the step doesn't run and EVY checks the model. If the model works, the task ends and your message is back in the box. If it doesn't, the task waits for it. A website the model fails to name is asked about once more, because the first answer after the model loads can come too late. If that fails too, the step is refused and the task ends or waits in the same way. When the model answers that it can't tell what a site is, or a step's page has no address EVY knows, saved permissions don't count: a step that needs a permission asks you, with the address, and any other goes ahead and EVY records that it couldn't tell. If the classifier can't start, for example because its library is missing, your messages wait, the status line says why, and EVY [repairs it](#the-parts-evy-needs). The same happens when it fails to check a step twice: that step doesn't run, and the task waits and carries on by itself once the classifier works. The [host replay report](../training/permissions/reports/8b53130ffcc6-host-replay.md) lists what the tests measured, including where the classifier added questions and what each part costs.

**When a question appears**, answer above the composer before the countdown ends. Each question has a two-minute limit, and the [time left in the step's check](architecture.html#permission-protocols) can end it sooner. A second question at once [fails closed](architecture.html#questions). **Stop** declines the question and cancels in-flight intent extraction. High-risk operations always require confirmation. Below high risk, **Allow and remember** takes effect when the runtime reports the step. Saved permissions expire after 30 days by default. Hermes' own questions never offer it.

**Permissions** in the chat header lists grants saved on this computer and up to 200 recorded events. EVY checks a grant again when it commits an allow, so a successful **Revoke** also refuses a waiting call that relies on the grant. If the write fails, the grant stays visible so you can retry. If the withdrawal succeeds but the list fails to refresh, the panel confirms the withdrawal and shows a warning. You can also retry a failed history read. See [questions and their lifetime](architecture.html#questions).

**The browser** tools are always on, and EVY runs without a browser. EVY uses your own browser, with your sign-ins and open tabs, through the browser maker's own tool server:

- **Which browser.** Your default browser when it is Chrome or Edge and is installed. Otherwise the first of Chrome and Edge that is installed. EVY looks each time an agent starts, and only at where the browsers are installed: neither a start nor a check connects to your browser. Firefox and Safari don't work yet.
- **When you have neither.** Nothing happens until a task first uses the browser. Then EVY looks again. If you installed one meanwhile, the task pauses while the agent starts again to use it. If not, on a Mac EVY pauses the task, installs Chrome without asking, and the task carries on by itself, a scheduled one too. EVY downloads Chrome from Google, checks Google's signature and puts it in the Applications folder of your home folder, without asking for an administrator password. It never replaces an app that is already there. **Stop** on the message ends the install and its task. EVY then doesn't install Chrome until you press **Install now**, and a task that needs the browser ends with the same message. If the install fails, or EVY closes in the middle of it, the task ends, the details of the message say why, and EVY doesn't try again until you press **Try again**. A browser you install yourself ends either wait. On Linux, Chrome's package needs administrator rights, so that task ends and EVY asks you to install Chrome or Edge (Chrome on arm64, where Edge has no build). Other tasks are not affected.
- **First time.** The browser has to let EVY connect. When a browser step fails because EVY can't reach it, EVY tells you the step in the chat's tool activity, once per reply: in Chrome, open `chrome://inspect/#remote-debugging` and turn on remote debugging; in Edge, the same at `edge://inspect/#remote-debugging`. Then ask EVY again.
- **When macOS blocks it.** macOS 27 keeps an app out of another app's data, and says so in a "Data Access Blocked" notification. EVY then tells you the switch to turn on, once per reply: System Settings > Privacy & Security > Files & Folders, your browser under EVY, or under the app you started EVY from (Terminal with `cargo run`).
- **Each time EVY connects.** Chrome asks "Allow remote debugging?" for every new connection, and the step fails after 60 seconds without your answer. EVY then tells you to click **Allow**, once per reply. Nothing is broken, so EVY repairs nothing. A scheduled task ends with that reason, as nobody is there to click.
- **What EVY installs.** Besides Chrome when you have neither browser, the browser tools need Google's `chrome-devtools-mcp`, and Node.js to run it. EVY uses the copy this computer has, or [installs the latest from npm](#how-evy-runs-pi-and-hermes) with the agent, without the package's install scripts. It runs it unchanged, with its usage statistics, performance lookups and update checks turned off. The model sees only the 17 of its tools that browse and act on pages, not its developer tools, and can't run its own scripts through it.
- **When that can't be installed.** The agent starts without its browser tools and is Ready. EVY says why in a message and in the agent's row of the parts, and tries again the next time the agent starts. **Stop** on that install ends only that install, and EVY doesn't try again until you press **Install now**. If the server goes missing while an agent runs, EVY installs it again between your tasks and starts the agent again to use it. An update of it that doesn't run is put back between your tasks.
- **What EVY checks.** The runtime's hook asks EVY about every browser step, like a file or a command: EVY decides before the step runs and records it. It knows which page a step works on from the step itself and from the list of open tabs the browser reports. There is no list of sites: the first time a step uses a site, the model on your computer names what the page is about from its address and title, and nothing leaves your computer. If the page EVY asked you about shows another address by the time you say yes, the step doesn't run.
- **When EVY asks.** On a bank, password or health page, EVY asks before reading it and before clicking or typing on it, every time, even when you asked for that page. On pages about taxes, email, messages, your calendar, contacts, documents, photos, school or an account, EVY asks once for that site and can remember your answer; if your request names the site, it doesn't ask. Other pages, like travel, shopping or news, go ahead without a question. A saved answer is for one site only. When nobody can answer, as in a scheduled task, the step waits for the question's time to run out and the task stops and says so.
- **What EVY can't see.** If the model can't tell what a page is about, a step that needs no permission goes ahead and EVY records that it couldn't tell. The model only sees the address and title, which the site chooses, so a misleading one can hide a bank or password page. In Phase 1 EVY can't see what happens inside the browser: redirects, pop-ups, form submissions and what a script does. Because it's your own browser, a step on a page where you're signed in acts as you. **Stop** ends a browser step.

**To turn commands off**, quit EVY, remove `"shell"` from both lists and restart with `cargo run -p evy-desktop`. Remove `"files"` the same way to turn files off. `"browser"` has to stay in both lists: EVY refuses to start without it. [Disabling native tools](architecture.html#permission-rollback) preserves saved grants and history.

## Tests and checks

[GitHub Actions](../.github/workflows/ci.yml) checks every pull request and push to `dev`.
Run the same checks from the repository root with Rust, Python 3 and `jq` installed.
Activate the [Python 3.12 training environment](../training/permissions/README.md) for
the CatBoost tests. The default tests run without Ollama. The permission classifier's tests
load the pinned CatBoost library, which `scripts/fetch-classifier.sh` downloads once into
`target/classifier` and checks against the SHA-256 that `config/install/catboost.json` pins;
without it they fail and name the script. Only the tests and CI need the script: EVY
downloads the library itself.

```sh
scripts/fetch-classifier.sh
cargo fmt --all -- --check
scripts/python-tests.sh training/permissions/artifacts/venv
scripts/clippy.sh
cargo nextest run --workspace --locked --no-fail-fast
cargo test --workspace --locked --doc
cargo shear --locked
cargo doc --workspace --no-deps --locked
```

Install [cargo-nextest](https://nexte.st/docs/installation/pre-built-binaries/) with the prebuilt installer (`curl -LsSf https://get.nexte.st/install.sh | sh`). Nextest sizes concurrency from available logical CPUs and skips doctests, so doctests stay on `cargo test --doc`. Install [cargo-shear](https://github.com/Boshen/cargo-shear), which finds unused and misplaced dependencies, at the version [`scripts/versions.env`](../scripts/versions.env) pins (`cargo install cargo-shear --locked --version <version>`). [`scripts/python-tests.sh`](../scripts/python-tests.sh) takes the training environment's folder, type-checks the training scripts with `ty` (from `training/permissions/requirements-dev.lock`, see the [training README](../training/permissions/README.md)) and runs their tests; it fails if Python discovers no tests or skips any. It then runs the Hermes hook's tests on the same Python. [`scripts/clippy.sh`](../scripts/clippy.sh) runs Clippy on every target, the screenshots target included.

**EVY Lint** also type-checks the Pi hook (`runtimes/pi/evy-hook.ts`) with `tsc --strict` against the latest Pi, which [`scripts/latest-runtimes.sh`](../scripts/latest-runtimes.sh) looks up, and the types of Node.js. [`scripts/pi-hook-check.sh`](../scripts/pi-hook-check.sh) holds the compiler options, and [`scripts/versions.env`](../scripts/versions.env) the TypeScript and `@types/node` pins. The script then runs the hook's tests on the `node` on your `PATH`, which must run TypeScript files as Node 24 does. To run it locally, pass it a scratch folder (`scripts/pi-hook-check.sh "$(mktemp -d)"`); it installs into that folder, never into `runtimes/pi`.

The two hooks are separate programs (TypeScript in Pi, Python in Hermes), so both suites replay the example requests and answers in [`config/fixtures/hooks/wire.json`](../config/fixtures/hooks/wire.json) against a stub server: an allow runs the step, a deny blocks it, an unreachable host or a malformed answer (one that tries to replace arguments included) blocks it, the report is sent and the hook's address and token are gone from the environment. A host test replays the same requests against the permission route, so the field names have one owner. The suites also run the tools of the Notes app, which are in both runtimes from one contract ([`config/contracts/notes.json`](../config/contracts/notes.json)), against a scripted `osascript`.

**The Notes app.** Adding to a note rewrites its whole body through the Notes app, so special formatting, such as ticked checklists, may be lost. EVY refuses to add to a note that is locked, has attachments or is shared. macOS lets a packaged app ask for the Notes app only when its `Info.plist` has `NSAppleEventsUsageDescription`, and under the hardened runtime also the Apple Events entitlement (`com.apple.security.automation.apple-events`). EVY has no packaging yet; it will need both.

**Before you push.** Install [prek](https://prek.j178.dev/) (`brew install prek` or `uv tool install prek`) and run `prek install` once in the repository; it installs a pre-commit and a pre-push hook from [`.pre-commit-config.yaml`](../.pre-commit-config.yaml). Each commit runs `cargo fmt --check`, the rules (below) on the staged files, ruff on the Python files, shellcheck on the scripts, actionlint on the workflows, Biome on the Pi hook and gitleaks on the staged changes. Each push checks the layers and the rules on every file, and runs the slow checks (below). `prek run --all-files` runs the commit hooks on every file. Hook versions are pinned in that file and prek downloads them on first use. **EVY Lint** runs the same hooks in CI, except `cargo fmt` and the rules (other jobs run those) and gitleaks, then type-checks and tests the Pi hook.

**The slow checks.** What is too slow for CI runs on your computer: [`scripts/pre-push.sh`](../scripts/pre-push.sh), the last pre-push hook, runs each of these when your branch changes something it covers, and stops the push when one fails:

- Clippy, and beside it the tests, doctests and screenshots with coverage and its two floors (below), the check that something runs every ignored test, and the repeats of the changed tests: after a change to the code, `config/`, `runtimes/`, `scripts/`, `training/` or `.github/`.
- The cost of the classifier, after a change to what the classifier is made of.

`scripts/pre-push.sh --live` also runs the live tests on the scripted model (below), and the repeats of the changed ones: after a change to `config/`, `runtimes/`, `.github/` or `crates/` (but not only `crates/evy-desktop/`). They take about 20 minutes, so no push runs them: run them when you want them.

[`scripts/lib/affected.sh`](../scripts/lib/affected.sh) has the exact paths, for this script and for the jobs in CI. A check that passed is not run again on the same files, so run `scripts/pre-push.sh` before you push: the push then has nothing left to run, and its connection to GitHub does not wait for the checks. `scripts/pre-push.sh --print` shows what it would run, and with `--live` what of the live tests.

**The rules.** [`docs/rules.md`](rules.md) holds the repository's rules, how each is checked and when a change needs the owner's `rules-change` label; [`AGENTS.md`](../AGENTS.md) lists them in one line each for coding agents. [`scripts/rules.sh`](../scripts/rules.sh) checks the ones Clippy cannot see, without a build: `--staged` for what is staged, `--all` for every file and the comparison with the base branch, `--files <paths>` for a few. [`scripts/rules-test.sh`](../scripts/rules-test.sh) tests that script. [`scripts/layers.sh`](../scripts/layers.sh) checks L1 to L4 against [`scripts/layers.json`](../scripts/layers.json), and [`scripts/layers-test.sh`](../scripts/layers-test.sh) tests it. **EVY Rules** runs all four, with the test of the test gates (below), and **EVY Rules change** runs [`scripts/rules-change.sh`](../scripts/rules-change.sh). In Claude Code, the hooks in [`.claude/hooks/`](../.claude/hooks/) run the rules on each file the agent edits, and the rules and `cargo fmt --check` before it stops.

**The test gates.** Two scripts check the tests themselves ([T2](rules.md#t2) and [T6](rules.md#t6) say how), and [`scripts/test-gates-test.sh`](../scripts/test-gates-test.sh) tests them.

- [`scripts/ignored-tests.sh`](../scripts/ignored-tests.sh): a CI job or the pre-push hook runs every ignored test.
- [`scripts/stress-changed.sh`](../scripts/stress-changed.sh): the tests your branch changes pass again and again. `--print` shows what it would run, `--profile live-scripted-1` repeats the live tests of that part.

`scripts/check.sh --changed` and the pre-push hook run both; only `scripts/pre-push.sh --live` repeats live tests, except those of `live_install`, which **EVY Live install** runs and repeats.

**Every check in one command.** [`scripts/check.sh`](../scripts/check.sh) runs the checks above and the ones below (the prek hooks, the rules, the layers, the test gates, cargo-deny, the audit of the npm and Python packages, the Python type check and tests, the Pi hook check, Clippy, the tests with coverage and its floor, doctests, the screenshots, cargo-shear and the docs), in parallel where they do not share a Cargo build. It prints one line per check with its result and its warning count, writes each check's output to `target/check/<check>.log` and the coverage report to `target/llvm-cov/html/index.html`, and exits with 1 if a check failed. It reads the tool versions and thresholds from [`scripts/versions.env`](../scripts/versions.env), as CI does, creates the training environment in `training/permissions/artifacts/venv` if it is missing, and stops if a tool it needs or the git hooks are not installed. `scripts/check.sh --changed` also checks what your branch changes: the coverage of its lines, with diff-cover, and its tests, run again and again. `scripts/check.sh --only <name>...` runs just the checks you name, with their output on the terminal, as the CI jobs do, and `scripts/check.sh --list` prints the names.

**The base branch.** `scripts/check.sh`, `scripts/rules.sh --all`, `scripts/stress-changed.sh` and the pre-push hook compare your branch with its base, as CI does with the pull request's. [`scripts/lib/base-branch.sh`](../scripts/lib/base-branch.sh) finds it: the nearest branch of `origin` whose last commit is in yours and not yet in `dev`, else `dev`. If the branch below yours got commits you have not merged, merge them, or name the base with `EVY_BASE=origin/<branch>`.

**The jobs in CI.** They run beside each other, all on Ubuntu:

- **EVY Formatting**, **EVY Lint**, **EVY Rules** and **EVY Rules change** always run. The last one needs two settings on GitHub, which [its workflow](../.github/workflows/rules-change.yml) names: when it ends in `startup_failure`, or a pull request waits for it forever, look there first.
- **EVY Changes** finds what the pull request affects, with `scripts/lib/affected.sh`. The jobs below are skipped when nothing they cover changed; a push to `dev` runs them all.
- **EVY Permission tests** type-checks the training scripts with ty, then runs them; it fails if Python discovers no tests or skips any.
- **EVY Clippy Linux** runs Clippy.
- **EVY Rust checks** checks the app as shipped, runs cargo-shear and builds the docs with rustdoc warnings as errors.
- **EVY Tests host Linux** and **EVY Tests desktop Linux** run the tests with Nextest. The desktop's also runs the doctests and renders the screenshots, using Mesa.
- **EVY Live install** runs the official installers, unless an earlier run did for the same releases.
- **EVY Live smoke** then runs three live tests that need no Ollama (see the live tests below).
- **EVY CI** passes when every job of `ci.yml` passed or was skipped. It is the one a pull request has to require of them.

Each Rust job restores a build cache of its own, saved by runs on `dev`, and the classifier library, cached by its pin. The jobs that build only the host install no Linux packages.

**The macOS build** is never checked in CI, only on the owner's Mac. `scripts/check.sh` and the pre-push hook build for the computer they run on, so on a Mac they run Clippy, the tests, the doctests and the screenshots (on Metal) for macOS. To run just those:

```sh
scripts/check.sh --only clippy tests-host tests-desktop doctests screenshots
```

A run that has both `tests-host` and `tests-desktop` builds the whole workspace once for all its tests. With only one of
them, as in CI, it builds only the crates that one needs.

**Debug information.** The development build has the line numbers of EVY's own code, and nothing of its dependencies: backtraces
stay readable and `target/` takes about half the space. To inspect variables in a debugger, build with
`CARGO_PROFILE_DEV_DEBUG=2`.

This command generates the screenshots locally.

```sh
cargo test --locked -p evy-desktop --test screenshots
```

The command writes its scenes in `target/screenshots/`.

**Coverage.** In `scripts/check.sh` and the pre-push hook, the tests and the screenshots run instrumented by
[cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov), and two checks read the result:

- **Coverage floor**: line coverage of the workspace must stay at or above `COVERAGE_FLOOR`
  in [`scripts/versions.env`](../scripts/versions.env), set to the measured share rounded down, minus one.
  Raise it as coverage grows.
- **Coverage of changed lines**, with `--changed` and in the hook:
  [diff-cover](https://github.com/Bachmann1234/diff_cover) requires that a share of the
  measured lines it adds or changes run in a test (`CHANGED_LINES_FLOOR` in the same file). A branch that changes no measured
  line passes.

Coverage leaves out `tests/` folders, the
`test-support` crate, `src/bin/` and the desktop's `main.rs`: the `COVERAGE_IGNORE` pattern in
`scripts/versions.env`. Adding a path to that pattern, in a reviewed pull request, is the only way around the
gates. To see coverage locally, install cargo-llvm-cov at the version `scripts/versions.env`
pins (`cargo install cargo-llvm-cov --locked --version <version>`) and
`rustup component add llvm-tools`, then run the command below. It builds in
`target/llvm-cov-target/`, apart from your regular build, and writes
`target/llvm-cov/html/index.html`. The checks also count the screenshots test, so their total is a
little higher.

```sh
. scripts/versions.env
cargo llvm-cov nextest --workspace --locked --html --ignore-filename-regex "$COVERAGE_IGNORE"
```

**Dependencies.** **EVY Dependencies** ([`deps.yml`](../.github/workflows/deps.yml)) runs
[cargo-deny](https://embarkstudios.github.io/cargo-deny/) with the rules in
[`deny.toml`](../deny.toml), over the dependencies EVY builds for Apple silicon Macs and x86-64 and
Arm Linux. On every pull request it checks that each dependency has a licence from the `allow`
list (all compatible with shipping EVY under GPL-3.0-only), comes from crates.io, has no
wildcard version, and that `openssl-sys` and `native-tls` stay out: EVY uses rustls. Several
versions of one crate are allowed, because nearly all of them come from the GPUI and iroh trees,
which EVY cannot unify. Pushes to
`dev`, a daily run and manual runs also check the [RustSec](https://rustsec.org/) advisories: a
known vulnerability, a yanked version or an unmaintained direct dependency fails the run, and
GitHub emails the failure. Pull requests skip the advisories, so a newly published advisory
cannot turn an unrelated pull request red. To run every check locally, install cargo-deny at the
version [`scripts/versions.env`](../scripts/versions.env) pins
(`cargo install cargo-deny --locked --version <version>`) and run the command below. Add a licence to `allow` only if it is compatible with GPL-3.0-only; ignore an
advisory only with an `ignore` entry whose reason says why it cannot affect EVY.

```sh
cargo deny --locked check
```

The same runs, and `scripts/check.sh`, audit the npm and Python packages outside `Cargo.lock`:
[`scripts/audit-pins.sh`](../scripts/audit-pins.sh) runs `npm audit` on what the latest Pi, pi-acp and
browser server install, and `pip-audit` on what the latest Hermes installs and on the two training
locks. [`scripts/latest-runtimes.sh`](../scripts/latest-runtimes.sh) looks the releases up; if it cannot,
the audit fails. No pin can be moved to answer a finding in one of the runtimes: it waits for their
next release. Any known vulnerability fails, unless
[`scripts/advisory-exceptions.json`](../scripts/advisory-exceptions.json) lists it with its date and
the reason EVY can live with it (one entry can list several advisories that share a reason). A listed
advisory that no longer matches a finding fails too. To run it alone:

```sh
scripts/audit-pins.sh "$(mktemp -d)"
```

[Dependabot](../.github/dependabot.yml) opens update pull requests every Monday, for releases at
least seven days old. [`dependabot-auto-merge.yml`](../.github/workflows/dependabot-auto-merge.yml)
turns on auto-merge for each one, so it is squash-merged once the required checks pass and stays
open if one fails. It updates the Cargo dependencies (minor and
patch updates in one pull request, at most three open), the actions in the workflows and in
the composite actions in `.github/actions/`, the toolchain in `rust-toolchain.toml` and the hook
revisions in `.pre-commit-config.yaml` (by hand, `prek update --freeze --cooldown-days 7` does the same).
`rust-version` in `Cargo.toml` is the pinned toolchain's minor
release (`1.100` for `1.100.1`): when a toolchain pull request moves to a new minor release,
raise it by hand in a follow-up pull request. A Biome hook update also needs the version in
`biome.json`'s `$schema` raised by hand, in a follow-up pull request. Dependabot never updates
`gpui` on its own: each `gpui-kit` release requires one exact `gpui`, so a `gpui-kit`
update brings it along in `Cargo.lock` (see `Cargo.toml`). Everything else stays manual: the
hashed Python locks in `training/permissions/`, which Dependabot cannot read (it only reads
`.txt` requirement files), recompiled as the
[training README](../training/permissions/README.md) shows; the tool versions in `scripts/versions.env`; and the pins in
`config/contracts/permission-classifier.json` (the bundle) and `config/install/catboost.json`
(the CatBoost library, whose version the bundle was exported with). Pi, Hermes, Node.js and the browser server have no pin.


The live tests drive the real Pi and Hermes. Run each live suite serially. They never use the programs or the home folder of your computer: `target/tmp/runtime-home/` stands for both, and the installers see it as `HOME`. The first run installs Pi, Hermes and the browser server there with their official installers (up to 15 minutes and 4 GB, so run `live-install` first: the other suites wait 4 minutes for an agent). Every live test then shares them and uses its own temporary data directory. They stay at the release they were installed at: delete the folder to install the latest.

`live_install` checks that install: both runtimes start on what the official installers left, and a second start installs nothing.

```sh
scripts/check.sh --only live-install
```

Only `live_model` needs a real model, and it never runs in CI: run it on your machine before you merge a change to `crates/evy-host`, `runtimes/` or `config/`. It needs Ollama with the model for your platform, and fails when Ollama gives EVY's copy of it another context than the configured one. When no Ollama answers at a loopback address, EVY starts it.

```sh
cargo test --locked -p evy-host --test live_model -- --ignored --test-threads=1
```

The other suites use a scripted model and need no Ollama. Quit yours first: some tests hold its default port, to check that nothing goes there. `live_engine` kills, stops and switches the runtimes in the middle of a reply and checks that the chat survives. `live_tools` also checks, from the request Pi sends, that Pi sends a prompt longer than 32,768 tokens whole; no test checks that the real model reads that far. Every live test but those starts its runtime's browser server on a profile no browser runs on, never yours. The browser tests in `live_browser` also need Chrome in `/Applications` (`/usr/bin/google-chrome` on Linux) and fail without it. Each one starts a throwaway headless browser on a new profile in the test's temporary folder, never your own, and only visits local test sites. When it ends, the browser, its tool server and the profile are gone.

```sh
scripts/check.sh --only live-scripted-1 live-scripted-2 live-scripted-3
```

**When the live tests run.** `scripts/pre-push.sh --live` runs `live_tools`, `live_approvals`, `live_engine` and
`live_browser` in three parts (the `live-scripted-1` to `-3` profiles of
[`.config/nextest.toml`](../.config/nextest.toml)), when your branch changes something they cover. For the same
changes, two jobs of [`ci.yml`](../.github/workflows/ci.yml) run one after the other: **EVY Live install**, then
**EVY Live smoke**, which runs three of those tests on what the first installed (the `live-smoke` profile): the
owner's decisions on Pi and on Hermes, and the browser on Pi, in the Chrome the runner image ships.

**EVY Live install** looks up the latest releases and prints them in the run's
summary. If an earlier run installed those releases, **EVY Live smoke** restores that install, which is kept
for seven days as a workflow artifact ([why](../.github/actions/runtime-installs/action.yml)). Otherwise the
job runs `live_install` in an empty home, repeats its tests if the pull request changes them, and saves the
result. So a new release of Pi, pi-acp, Hermes or the browser server can turn these checks, **EVY Lint** or the audit red with no change of ours:
compare the versions in the summary with those of the last green run.

**Model benchmarks.** `model_benchmark` measures the agent's model for this platform (`qwen3.5:9b-mlx` on macOS, `qwen3.5:9b` on Linux, or `EVY_MODEL`) through the host's own code, or [Claude](#using-claude-while-you-develop) where you chose it. It is a tool, not a test, and needs Ollama with that model, or Claude Code. Run it after a change to a prompt or to the model.

- `intent` extracts the owner's request from each case in `training/permissions/intent/cases.jsonl`. It prints the delays and every miss, and writes one JSON line per case under `training/permissions/artifacts/intent/`; `python3 training/permissions/intent/evaluate.py` adds up the scores from there. A run the model cannot finish writes nothing.
- `pages` names 72 fictional sites from their address and title. It prints every miss and the delays, and fails if a bank or password page would go ahead without a question.
- `steer` reads whether each of 80 fictional messages, sent while EVY works on a task, is about that task. It prints every miss, the score of each label and the delays, and fails if a message that should wait would steer, or if under 80% of those about the task do.

`--split tune` runs the half to work on the prompt with; `--split final` runs the held-out half.

```sh
cargo run --locked -p evy-host --example model_benchmark -- intent
python3 training/permissions/intent/evaluate.py
cargo run --locked -p evy-host --example model_benchmark -- pages --split final
cargo run --locked -p evy-host --example model_benchmark -- steer
```

The host replay puts every operation in `config/fixtures/host/permissions.json` through the rules alone and through the rules with the classifier, and every step of `training/permissions/tests/permission_replays.json` through the rules with the classifier, and compares the counts with `config/fixtures/host/host-replay.json`. It runs with the default tests once `scripts/fetch-classifier.sh` has fetched the library. The cost measurement (time per step, first start, memory) is ignored by default, as it needs a release build; the pre-push hook runs it. The first run after a download can go over the budget for the start, because macOS scans the library when it is first loaded:

```sh
cargo test --locked -p evy-host --lib classifier::replay
cargo nextest run --release --locked -p evy-host --test classifier_cost --run-ignored only --profile classifier-cost --no-capture
```

## Size of the codebase

Lines in the tracked files on 21 December 2026, blank lines included. Lock files and the classifier's model files are left out.

| Part | Lines |
| --- | ---: |
| App code, configuration, scripts and CI (the rest) | 48,626 |
| Tests: `tests/` folders, test modules inside source files, `test-support` and the fake runtime | 39,422 |
| Fixtures: `config/fixtures/` | 19,405 |
| Training: `training/`, with its data, reports and tests | 14,827 |
| Comments in all of the code above | 6,497 |
| Docs: `docs/` and the Markdown files outside `training/` | 3,361 |
| Total | 132,138 |

A comment line counts once, as a comment, and not in the part it sits in.
