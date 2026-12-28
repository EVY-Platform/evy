# EVY

EVY is an open-source personal assistant for your phone and computer. Ask "Can I still get the train to Grandma's on Sunday?" and the answer accounts for both the weekend trackwork and your usual route. EVY looks up the public notice while your phone keeps Grandma's address private.

The desktop app chats with a local model, switches between the Pi and Hermes agents mid-conversation, schedules prompts and syncs chats between hosts.

## Run EVY from source

### Prerequisites

| System | You need |
| --- | --- |
| macOS | A Mac with Apple silicon, and Rust via `rustup` |
| Linux | Rust via `rustup`, the system libraries GPUI needs and a Vulkan driver (Mesa is fine) |

The repository pins the Rust toolchain. EVY needs no Docker.

Ubuntu:

```sh
sudo apt install cmake pkg-config gcc libc6-dev make git curl ca-certificates zstd libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libxcb1-dev libx11-xcb-dev fontconfig libfontconfig1-dev libfreetype6-dev libvulkan-dev mesa-vulkan-drivers fonts-dejavu-core
```

Arch:

```sh
sudo pacman -S cmake pkgconf gcc make git curl ca-certificates zstd libxkbcommon libxkbcommon-x11 wayland libxcb libx11 fontconfig freetype2 vulkan-icd-loader vulkan-headers vulkan-swrast ttf-dejavu
```

### Start the app

```sh
cargo build && cargo run -p evy-desktop
```

`cargo build` also makes `evy-classifier`, the program that checks each step of an agent. EVY starts it from the folder its own program is in, and says when it is missing. It downloads the program's library the first time it starts.

The status line says **Ready** once every part EVY needs works. A message you send before that waits and goes out by itself. Press ⌘D (Ctrl+D on Linux) to inspect the runtime, model, peers and logs.

The first start needs an internet connection and takes a while. EVY uses the Ollama and the agent (Pi or Hermes) this computer has, and installs what is missing with the official installers. That can ask for an administrator's password. A chat that opens by itself says what EVY installs and how far it is, with **Stop**. It also downloads the model:

| System | Model | Size |
| --- | --- | ---: |
| macOS | `qwen3.5:9b-mlx` | 8.9 GB |
| Linux | `qwen3.5:9b` | 6.6 GB |

When a [part EVY needs](docs/dev_notes.md#the-parts-evy-needs) is missing or stops working, EVY stops ordinary work and fixes it: your messages and a running task wait until it works. If EVY can't fix it, a message in a chat says why, with **Try again**. If your saved chats or permissions can't open, the start screen says so.

EVY runs without a browser. On a Mac with neither Chrome nor Edge, it installs Chrome when a task first uses the browser. On Linux it asks you to install one then.

### Configuration

EVY works out of the box and never reads a `.env` file. To use another model, or an Ollama on another computer, press **Change the model** in the **Tools** panel. EVY checks your choice, then uses it without a restart. `EVY_MODEL` and `EVY_OLLAMA_URL` win over what you chose there: export the variable in your shell and start EVY from that shell. [`.env.example`](.env.example) lists every override and its default. While you develop, each part of EVY that asks a model can [use Claude](docs/dev_notes.md#using-claude-while-you-develop) in place of the local model.

| System | Data directory |
| --- | --- |
| macOS | `~/Library/Application Support/EVY/default` |
| Linux | `$XDG_DATA_HOME/EVY/default` when `XDG_DATA_HOME` is an absolute path, else `~/.local/share/EVY/default` |

Each agent keeps its own profile in the data directory: Pi's in `runtimes/pi/home/agent` and Hermes' in `runtimes/hermes/data/profiles/evy`. You can edit both, and EVY keeps your edits, including tools you add. At every start it sets only what its permission checks and its own tools need. EVY's defaults, and a model that a variable names, reach a new profile only. **Change the model** writes your choice into both profiles, once, after it says what it replaces. The panel and EVY's status line say when a profile names another model than EVY's.

`--data-dir` takes precedence over `EVY_DATA_DIR`. Run `cargo run -p evy-desktop -- --help` for all options.

### Try syncing two hosts

```sh
scripts/dev-two-hosts.sh
```

This starts two connected hosts on the same computer, each with its own data directory. You need `jq`. Start a conversation in one window and continue it in the other. Press Ctrl-C to stop both.

On Linux, if a firewall blocks local discovery, use the relay or pass `--peer-addr`.

## Run tests

The default tests need Rust, [cargo-nextest](https://nexte.st/docs/installation/pre-built-binaries/) and no Ollama. `scripts/fetch-classifier.sh` downloads the pinned CatBoost library once.

```sh
scripts/fetch-classifier.sh
cargo nextest run --workspace --locked --no-fail-fast
```

`scripts/check.sh` runs every check CI runs, and `scripts/check.sh --list` names them. Install the git hooks once with [prek](https://prek.j178.dev/): `prek install`. The [dev notes](docs/dev_notes.md#tests-and-checks) cover the live tests, coverage, CI jobs and dependency audits.

The tests check for hardcoded settings: endpoints, durations, queue sizes, UI sizes, command-line defaults and fallback values. Keep settings in [`config/`](config/) and test data in [`config/fixtures/`](config/fixtures/). A contract that something besides Rust reads (a training script, SQL, owner-facing text) goes in [`config/contracts/`](config/contracts/). Names only Rust uses (enum spellings, protocol ids, OS constants) are typed constants in the code.

## Docs

| Doc | What it covers |
| --- | --- |
| [Vision](docs/vision.md) | What people can do with EVY and what they control |
| [Roadmap](docs/roadmap.md) | The seven milestones and how to tell when each is complete |
| [Phase 1 user experience](docs/phase_1.md) | Installation, device pairing and everyday requests |
| [Phase 1 technical design](docs/phase_1_specs.md) | How devices run tasks and keep conversations in sync |
| [Desktop architecture](docs/architecture.html) | How the desktop app works, with its permission rules, hook protocol and classifier |
| [Dev notes](docs/dev_notes.md) | Installs, the Tools panel, permissions, the browser, tests and CI |
| [Rules](docs/rules.md) | The repository's rules and how each is checked |
| [Tools and protocols](docs/tools.md) | Options under consideration and open questions |
