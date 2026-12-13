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
cargo test -p evy-host --test live_pi --test live_hermes --test live_engine --test live_tools -- --ignored --test-threads=1
```

## Explore the design

- [Vision](docs/vision.md) explains what people should be able to do with EVY and what they control.
- [Roadmap](docs/roadmap.md) sets out the seven milestones and how to tell when each is complete.
- [Phase 1 user experience](docs/phase_1.md) walks through installation, device pairing and everyday requests.
- [Phase 1 technical design](docs/phase_1_specs.md) describes how devices run tasks and keep conversations in sync.
- [Desktop architecture](docs/architecture.html) explains how the macOS app works and how to run the live tests.
- [Tools and protocols](docs/tools.md) records the options under consideration and the questions still open.
