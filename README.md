# EVY

EVY is an open-source personal assistant designed to work on your phone and computer. You should be able to ask “Can I still get the train to Grandma’s on Sunday?” and get an answer that accounts for both the weekend trackwork and your usual route. EVY can look up the public notice while your phone keeps Grandma’s address private.

## The first milestone

The first milestone is a conversation you can carry across your own devices and the channels you already use. You could ask EVY on WhatsApp to quiz you every Sunday, then answer the first question by email. Simple tasks should work offline. For more demanding work, you can choose to connect an external model provider.

Later milestones build on that assistant. You could share a surf forecast app that friends can use with their own favourite spots, compare rides from independent providers, or have the porch light come on when the groceries arrive.

## Run EVY

The macOS app lets you chat with a local model, switch between Pi and Hermes mid-conversation, schedule prompts and sync chats between hosts.

### Prerequisites

- A Mac with Apple silicon.
- Rust via `rustup`. The repository pins the toolchain.
- Docker running with access to macOS loopback through `host.docker.internal` or [another gateway](#configuration).
- Ollama (`brew install ollama`).

EVY starts Ollama, downloads `qwen3.5:9b-mlx` (about 8.9 GB) and builds the runtime images as needed. If you run Ollama yourself, use `OLLAMA_CONTEXT_LENGTH=65536 ollama serve`: both runtimes use its full context.

### Start the app

```sh
cargo run -p evy-desktop
```

Wait for **Ready** before sending a message. Press ⌘D to inspect the runtime, model, peers and logs.

### Configuration

EVY works out of the box and never reads a `.env` file. To change the model (`EVY_MODEL`), Ollama address (`EVY_OLLAMA_URL`) or Docker gateway (`EVY_DOCKER_HOSTNAME`), export the variable in your shell and restart EVY from that shell. See [`.env.example`](.env.example) for all overrides and defaults.

Only set `EVY_ALLOW_CUSTOM_GATEWAY=1` for a gateway you trust. Runtime containers send the MCP access token to it over plain HTTP.

EVY stores data in `~/Library/Application Support/EVY/default`. The `--data-dir` flag takes precedence over `EVY_DATA_DIR`. Run `cargo run -p evy-desktop -- --help` for all options.

### Permissions

Pi and Hermes start with EVY's time and schedule tools only, and those never ask a permission question. Their own file tools are off by default. Once they are on, EVY checks every call before it runs.

**How EVY decides.** EVY gives each call four labels from the facts the runtime reports: access (ordinary or sensitive), action (routine or consequential), risk (low, medium or high) and category (such as files, email or banking). The rules in [`config/contracts/permissions.json`](config/contracts/permissions.json) then apply in this order:

1. Anything I told EVY not to do is denied. If EVY cannot establish a label, the step pauses: it does not run and nothing is asked.
2. Sensitive access needs an access check. A consequential action needs an action check. Medium or high risk with neither needs an action check.
3. My specific request in the current chat covers the checks it names for one call, at any risk. It never saves a permission. A scheduled run has no such request.
4. At high risk EVY asks every remaining check, ignores saved permissions and never remembers the answer.
5. At medium risk or lower, a permission I saved for the category covers its check. Whatever is left is asked, access before action.

Reading and changing files inside the runtime's workspace is routine and low risk, so it runs without a question. A path outside the workspace or an unknown tool pauses.

**Native tools.** `native_tools` in [`config/host.json`](config/host.json) lists the groups each runtime may use. Both lists are empty by default. Settings are compiled in, so restart with `cargo run` after a change.

| Group | Pi | Hermes |
| --- | --- | --- |
| `files` | `read`, `write`, `edit` | `read_file`, `write_file`, `patch`, `search_files` |

Settings validation refuses the `shell` group (Pi `bash`, Hermes `terminal`): commands would run in the runtime's own container, beside its profile, its credentials and EVY's gate credential. Hermes' `process_manage` is in no group, and EVY's gate refuses it and every other built-in tool that is not turned on.

Each runtime has an EVY gate: a Pi extension or a wrapper around Hermes' tool dispatch. It asks EVY before the call (`prepare`), checks again with the final arguments just before the effect (`claim`) and reports what happened (`complete`). A file that changed in between is not written. The gate's credential is an owner-only file, new for each launch, in a directory mounted read-only. If the gate is missing, modified or writable, native tools stay off while chat and EVY's tools keep working. If EVY does not answer, the call does not run.

**Questions and saved permissions.** A question appears above the composer. Approving covers that one call. **Allow and remember** is offered below high risk and saves a permission for the category. Saved permissions belong to this Mac, survive restarts and runtime switches, and last until I revoke them. The **Permissions** button in the chat header lists them, each with **Revoke**. Revoking also stops a call that permission allowed if it has not started yet. **What did EVY do?** in the same panel shows the latest 200 decisions and outcomes, without prompts, recipients, amounts or contents.

- A question waits 2 minutes. If I don't answer, EVY stops the reply and says so in the chat, scheduled runs included. One question waits at a time: a second one at once stops the reply and allows nothing.
- An approved call must start within 2 minutes or the approval expires.
- **Stop** declines the waiting question and cancels approved calls that have not started. A later click changes nothing.
- After a restart, a question that was waiting is gone. Approved calls that had not started expire, and calls that had started without a recorded result are marked unknown. EVY never runs them again.

**Local intent extraction.** To tell whether I asked for something specific, EVY makes a separate, tool-free call to Qwen 3.5 9B in Ollama. It sends nothing unless the Ollama address is loopback. EVY does not download this model: run `ollama pull qwen3.5:9b`. `intent.mode` in [`config/model.json`](config/model.json) is `off`, `shadow` or `enforce`. The default, `shadow`, never changes a decision and logs only the number of requests, exclusions and unresolved items it found. The [benchmark](crates/evy-host/tests/live_intent.rs) found no case where extraction covered something I had not asked for, but it missed some real requests. Until it improves, rule 3 applies only in `enforce` mode.

**Permission classifier.** The optional CatBoost classifier predicts the same four labels. It needs the `permission-catboost` Cargo feature, loads `libcatboostmodel` at runtime only if its SHA-256 matches [`config/contracts/permission-classifier.json`](config/contracts/permission-classifier.json) and refuses to load if its scores drift from the bundle's golden vectors. `classifier.mode` in `config/host.json` defaults to `off`. Turns do not use it yet: the rules above decide. See [`training/permissions`](training/permissions/README.md).

**Known limitations.**

- Hermes asks its own question before each file change, before EVY's check, even for workspace changes EVY would allow. EVY shows it as a question and counts my answer for its own check of the same file. If EVY cannot match the two, I may be asked twice. Pi asks nothing of its own.
- A read is not checked again at `claim`. A file that changes in between is returned as it is when read.
- Hermes' multi-file patches and cross-profile writes are refused.
- Docker Desktop maps the gate's owner-only files to the container user. A Linux Docker host would not, so native tools would stay off there.

**Turning native tools off.** Quit EVY normally: shutdown declines waiting questions and cancels approved calls that have not started. Set `native_tools` back to `[]` for both runtimes and restart. The runtime profiles are rewritten at each start, so neither runtime gets native tools or a gate. Scheduling and EVY's other tools keep working. The permission store (`permissions/permissions.sqlite3` in the data folder) is left as it was: saved permissions, revocations and history remain, and an interrupted call stays unknown and is never run again.

### Try syncing two hosts

```sh
scripts/dev-two-hosts.sh
```

This starts two connected hosts on the same Mac with separate data directories. Start a conversation in one window and continue it in the other. Press Ctrl-C to stop both.

### Run tests

The default tests run without Docker or Ollama.

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The tests check for hardcoded values. Keep settings in [`config/`](config/), protocol and storage contracts in [`config/contracts/`](config/contracts/) and test data in [`config/fixtures/`](config/fixtures/).

The live tests need Docker and Ollama:

```sh
cargo test -p evy-host --test live_pi --test live_hermes --test live_engine -- --ignored --test-threads=1
```

The tool and permission tests need Docker only. The intent benchmark needs Ollama with `qwen3.5:9b`:

```sh
cargo test -p evy-host --test live_tools --test live_approvals -- --ignored --test-threads=1
cargo test -p evy-host --test live_intent -- --ignored --test-threads=1 --nocapture
```

## Explore the design

- [Vision](docs/vision.md) explains what people should be able to do with EVY and what they control.
- [Roadmap](docs/roadmap.md) sets out the seven milestones and how to tell when each is complete.
- [Phase 1 user experience](docs/phase_1.md) walks through installation, device pairing and everyday requests.
- [Phase 1 technical design](docs/phase_1_specs.md) describes how devices run tasks and keep conversations in sync.
- [Desktop architecture](docs/architecture.html) explains how the macOS app works and how to run the live tests.
- [Tools and protocols](docs/tools.md) records the options under consideration and the questions still open.
