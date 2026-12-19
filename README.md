# EVY

EVY is an open-source personal assistant designed to work on your phone and computer. You should be able to ask “Can I still get the train to Grandma’s on Sunday?” and get an answer that accounts for both the weekend trackwork and your usual route. EVY can look up the public notice while your phone keeps Grandma’s address private.

## The first milestone

The first milestone is a conversation you can carry across your own devices and the channels you already use. You could ask EVY on WhatsApp to quiz you every Sunday, then answer the first question by email. Simple tasks should work offline. For more demanding work, you can choose to connect an external model provider.

Later milestones build on that assistant. You could share a surf forecast app that friends can use with their own favourite spots, compare rides from independent providers, or have the porch light come on when the groceries arrive.

## Run EVY

The desktop app lets you chat with a local model, switch between Pi and Hermes mid-conversation, schedule prompts and sync chats between hosts.

### Prerequisites

On macOS:

- A Mac with Apple silicon.
- Rust via `rustup`. The repository pins the toolchain.
- Ollama (`brew install ollama`).

On Linux:

- Ollama.
- Rust via `rustup`. The repository pins the toolchain.
- The system libraries GPUI needs, and a Vulkan driver. Mesa is fine.

Ubuntu:

```sh
sudo apt install clang cmake pkg-config gcc libc6-dev make git curl ca-certificates zstd libzstd-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libxcb1-dev libx11-xcb-dev fontconfig libfontconfig1-dev libfreetype6-dev libasound2-dev libssl-dev libvulkan-dev mesa-vulkan-drivers fonts-dejavu-core
```

Arch:

```sh
sudo pacman -S clang cmake pkgconf gcc make git curl ca-certificates zstd libxkbcommon libxkbcommon-x11 wayland libxcb libx11 fontconfig freetype2 alsa-lib openssl vulkan-icd-loader vulkan-headers vulkan-swrast ttf-dejavu
```

Both systems need an internet connection the first time EVY starts each runtime. EVY needs no Docker.

EVY starts Ollama, downloads the model for this computer and installs Pi and Hermes as needed. On macOS that model is `qwen3.5:9b-mlx` (about 8.9 GB). On Linux it is `qwen3.5:9b` (about 6.6 GB). If you run Ollama yourself, use `OLLAMA_CONTEXT_LENGTH=65536 ollama serve`: both runtimes use its full context.

### How EVY runs Pi and Hermes

EVY runs Pi and Hermes as ordinary programs on this computer. The first time each one starts, EVY downloads the pinned versions: Node.js 24.24.0 for Pi, uv 0.13.5 and Python 3.14.9 for Hermes, and each runtime at a pinned release or commit. It checks every download against its SHA-256, builds the runtime in `runtimes/installs/` in the data directory, and checks the versions before it uses it. A failed or interrupted install leaves nothing behind and starts again next time. When the pins change, EVY builds the new install and removes the old one. The pins are in [`config/runtimes/toolchain.json`](config/runtimes/toolchain.json) and `config/runtimes/<runtime>/install.json`.

Each runtime keeps its profile, sessions and workspace in the data directory. EVY never reads or writes `~/.pi`, `~/.hermes`, `~/.npm` or `~/.local`. It starts each runtime with a short list of environment variables, such as `PATH`, the locale and proxy settings, so the API keys and tokens in your shell don't reach it. The runtimes reach EVY's tool server on `127.0.0.1` only.

To stop a runtime, EVY asks its whole process group to quit, then ends it after a timeout. If EVY crashed, its next start ends what the last run left behind. It checks a recorded process's start time first, so it never signals an unrelated program that reused the process ID.

### Start the app

```sh
cargo run -p evy-desktop
```

Wait for **Ready** before sending a message. Press ⌘D (Ctrl+D on Linux) to inspect the runtime, model, peers and logs.

### Configuration

EVY works out of the box and never reads a `.env` file. To change the model (`EVY_MODEL`) or Ollama address (`EVY_OLLAMA_URL`), export the variable in your shell and restart EVY from that shell. Both runtimes use the same Ollama address as EVY. See [`.env.example`](.env.example) for all overrides and defaults.

On macOS, EVY stores data in `~/Library/Application Support/EVY/default`. On Linux it uses `$XDG_DATA_HOME/EVY/default` when `XDG_DATA_HOME` is an absolute path, and `~/.local/share/EVY/default` otherwise. The `--data-dir` flag takes precedence over `EVY_DATA_DIR`. Run `cargo run -p evy-desktop -- --help` for all options.

### On Linux

- An Ollama that is already running as a system service keeps its own context length. Set `OLLAMA_CONTEXT_LENGTH=65536` for that service, or stop it and let EVY start Ollama.
- If a firewall blocks local discovery, use the relay or pass `--peer-addr`.

### Permissions

Pi and Hermes start with EVY's time and schedule tools and their [native file and command tools](docs/architecture.html#native-tools), which run behind EVY's gate. `native_tools.pi` and `native_tools.hermes` in [config/host.json](config/host.json) are `["files", "shell"]` by default.

**Commands** run on this computer as you, in the runtime's workspace, with your `HOME` and `PATH`. In Phase 1 nothing isolates them: a command can reach your files, the network, the runtime's own profile and credentials, and the key EVY gives the runtime's gate. EVY never asks just because something is a command. It asks only when what the command touches needs access or an action you haven't allowed, as it does for a file. EVY reads that from the command's words. When it can't tell, for example for a path outside the workspace or a pipe, the command runs and EVY records that it couldn't tell what the command touched. This check tells you what happened. It is not a barrier. [Isolating commands](docs/architecture.html#native-tools) is Phase 2. When Hermes asks its own question about a command EVY already allowed, EVY answers "once" for that command, so Hermes saves nothing. **Stop** ends the command that is running. Something a command leaves running in the background, such as a web server started with `&` or a Hermes background command, keeps running so later steps can use it. EVY ends it when the runtime stops: when you switch runtimes, when you quit EVY, or the next time EVY starts after a crash. To recognise these processes, EVY gives every command one extra variable, `EVY_COMMAND_MARK`, and has its shell hold a small mark file open. EVY never ends a process that doesn't carry the mark. A process that drops both is left running, and EVY notes that in its log.

Scheduled turns have read-only workspace access and run no commands. During a chat, Pi can read and create files silently. It needs one-time approval to edit or replace an existing file. Hermes asks before each write or patch and rejects a change if the file changed during review. That ACP question and the gate's question are independent: EVY never answers one from the other, even when the tool-call ID matches. The gate still checks the edit separately, so an edit can ask twice. See [known limitations](docs/architecture.html#permission-limits).

EVY's rules decide every step. Two helpers on this computer join them on every chat turn, and there is no setting to turn either one off:

- **The agent's own model** (`qwen3.5:9b-mlx` on macOS, `qwen3.5:9b` on Linux) reads what you asked for when a turn first uses a native tool, and the first time a step uses a website it names what the site is about from its address and title. A [matching request](docs/architecture.html#intent) can spare you a question below high risk, and a matching "don't" or "I'll do it myself" refuses that step without asking. The step waits up to 30 seconds for your message to be read and up to 5 seconds for a site's name. Nothing is sent off this computer. Scheduled runs are never read.
- **A [permission classifier](docs/architecture.html#classifier)**, four small CatBoost models packaged with EVY, looks at every file, command and browser step. It can add a question and never removes one. It never sees your words, a path, an address or a page's name.

**When one of them is missing.** If the model is missing, too slow or gives an answer EVY can't check, nothing you wrote counts as permission and the ordinary questions apply. A website it can't name goes ahead without a question and EVY records that it couldn't tell, so a bank or password page can open unasked. The first site after the model loads usually isn't named in time. Until the model is ready, or while it runs on another computer, the status line says EVY may ask you more often. If the classifier can't start, for example because its library is missing, the status line says EVY is checking each step with its rules alone and the rules decide as before. Neither one ever stops ordinary work. The [host replay report](training/permissions/reports/398f778d2dba-host-replay.md) lists what the tests measured, including where the classifier added questions and what each part costs.

**When a question appears**, answer above the composer before the countdown ends. Each question has a two-minute limit, and the [time left in the gate's prepare budget](docs/architecture.html#permission-protocols) can end it sooner. A second question at once [fails closed](docs/architecture.html#questions). **Stop** declines the question, cancels approvals that haven't been claimed and cancels in-flight intent extraction. High-risk operations always require confirmation. Below high risk, **Allow and remember** takes effect when the runtime claims the approved operation. Saved permissions expire after 30 days by default. Hermes' own questions never offer it.

**Permissions** in the chat header lists grants saved on this computer and up to 200 recorded events. A successful **Revoke** also blocks pending calls that rely on the grant. If the write fails, the grant stays visible so you can retry. If the withdrawal succeeds but the list fails to refresh, the panel confirms the withdrawal and shows a warning. You can also retry a failed history read. See [questions and their lifetime](docs/architecture.html#questions).

**The browser** is off by default. To turn it on for a runtime, quit EVY, add `"browser"` to its list (for example `["files", "shell", "browser"]`) and restart. EVY then uses your own browser, with your sign-ins and open tabs, through the browser maker's own tool server:

- **Which browser.** Your default browser when it is Chrome or Edge. Otherwise the first of Chrome and Edge that is installed. If neither is installed, the browser tools stay off and EVY's log says why. Firefox and Safari don't work yet.
- **First time.** The browser has to let EVY connect once. EVY tells you in the chat when it can't reach it: in Chrome, open `chrome://inspect/#remote-debugging` and turn on remote debugging; in Edge, the same at `edge://inspect/#remote-debugging`. Then ask EVY again.
- **What EVY installs.** The first time the browser is on, EVY downloads Google's `chrome-devtools-mcp` 1.16.0 with its own copy of Node.js (about 130 MB, in `runtimes/installs/`). It runs it unchanged, without the package's install scripts, with its usage statistics, performance lookups and update checks turned off. The runtime starts it. Pi and Hermes stay the same installs.
- **What EVY checks.** Every browser step goes through EVY's gate, like a file or a command: EVY decides before the step runs and records it. It knows which page a step works on from the step itself and from the list of open tabs the browser reports. There is no list of sites: the first time a step uses a site, the model on your computer names what the page is about from its address and title, and nothing leaves your computer.
- **When EVY asks.** On a bank, password or health page, EVY asks before reading it and before clicking or typing on it, every time, even when you asked for that page. On pages about taxes, email, messages, your calendar, contacts, documents, photos, school or an account, EVY asks once for that site and can remember your answer; if your request names the site, it doesn't ask. Other pages, like travel, shopping or news, go ahead without a question. A saved answer is for one site only. When nobody can answer, as in a scheduled task, the step waits for the question's time to run out and the task stops and says so.
- **What EVY can't see.** If the model can't tell what a page is about, or isn't ready, the step goes ahead and EVY records that it couldn't tell. The model only sees the address and title, which the site chooses, so a misleading one can hide a bank or password page. In Phase 1 EVY can't see what happens inside the browser: redirects, pop-ups, form submissions and what a script does. Because it's your own browser, a step on a page where you're signed in acts as you. If the gate is missing or broken, the browser tools don't run and chat and EVY's own tools keep working. **Stop** ends a browser step.

**To turn commands off**, quit EVY, remove `"shell"` from both lists and restart with `cargo run -p evy-desktop`. To turn file tools off too, set both lists to `[]`. [Disabling native tools](docs/architecture.html#permission-rollback) preserves saved grants and history.

### Try syncing two hosts

```sh
scripts/dev-two-hosts.sh
```

This starts two connected hosts on the same computer with separate data directories. You need `jq`. Start a conversation in one window and continue it in the other. Press Ctrl-C to stop both.

### Run tests

[GitHub Actions](.github/workflows/ci.yml) checks every pull request and push to `dev`.
Run the same checks from the repository root with Rust, Python 3 and `jq` installed.
Activate the [Python 3.12 training environment](training/permissions/README.md) for
the CatBoost tests. The default tests run without Ollama. The permission classifier's tests
load the pinned CatBoost library, which `scripts/fetch-classifier.sh` downloads once into
`target/classifier` and checks against its pinned SHA-256; without it they fail and name the
script.

```sh
scripts/fetch-classifier.sh
cargo fmt --all -- --check
python3 -m unittest discover -s training/permissions/tests
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --locked -p evy-desktop --test screenshots -- -D warnings
cargo nextest run --workspace --locked --no-fail-fast
cargo test --workspace --locked --doc
cargo shear --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
ty check training/permissions
```

Install [cargo-nextest](https://nexte.st/docs/installation/pre-built-binaries/) with the prebuilt installer (`curl -LsSf https://get.nexte.st/install.sh | sh`). Nextest sizes concurrency from available logical CPUs and skips doctests, so doctests stay on `cargo test --doc`. Install [cargo-shear](https://github.com/Boshen/cargo-shear), which finds unused and misplaced dependencies, at the version the "Install cargo tools" step in [`ci.yml`](.github/workflows/ci.yml) pins (`cargo install cargo-shear --locked --version <version>`). The `ty` type checker comes from `training/permissions/requirements-dev.lock`, installed into the same environment (see the [training README](training/permissions/README.md)).

**EVY Lint** also type-checks the Pi gate (`runtimes/pi/evy-approval.ts`) with `tsc --strict` against the Pi package pinned in [`config/runtimes/pi/install.json`](config/runtimes/pi/install.json) and the types of the Node EVY installs. The step "Type-check the Pi gate" in [`ci.yml`](.github/workflows/ci.yml) holds the TypeScript and `@types/node` pins and the compiler options. To run it locally, set `RUNNER_TEMP` to a fresh temporary folder, `TYPESCRIPT_VERSION` and `TYPES_NODE_VERSION` to those pins, and run the step's commands from the repository root; it installs into that folder, never into `runtimes/pi`.

**Before you push.** Install [prek](https://prek.j178.dev/) (`brew install prek` or `uv tool install prek`) and run `prek install` once in the repository; it installs a pre-commit and a pre-push hook from [`.pre-commit-config.yaml`](.pre-commit-config.yaml). Each commit runs `cargo fmt --check`, ruff on the Python files, shellcheck on the scripts, actionlint on the workflows, Biome on the Pi gate and gitleaks on the staged changes. Each push runs Clippy on every target, the screenshots test included. `prek run --all-files` runs the commit hooks on every file. Hook versions are pinned in that file and prek downloads them on first use. **EVY Lint** runs the same hooks in CI, except the two cargo hooks (other jobs run those) and gitleaks, then type-checks the Pi gate.

**Every check in one command.** [`scripts/check.sh`](scripts/check.sh) runs the checks above and the ones below (the hooks, cargo-deny, the Python type check and tests, the Pi gate type check, Clippy, the tests with coverage and its floor, doctests, the screenshots, cargo-shear and the docs), in parallel where they do not share a Cargo build. It prints one line per check with its result and its warning count, writes each check's output to `target/check/<check>.log` and the coverage report to `target/llvm-cov/html/index.html`, and exits with 1 if a check failed. It reads the tool versions and thresholds from [`ci.yml`](.github/workflows/ci.yml), creates the training environment in `training/permissions/artifacts/venv` if it is missing, and stops if a tool it needs is not installed. `scripts/check.sh --changed` also checks the lines your branch changes against `dev`: their coverage with diff-cover and, as advice only, mutation testing. Mutation testing rewrites the checkout while it runs, so `--changed` needs every change committed.

**EVY Formatting**, **EVY Lint** and **EVY Permission tests** run on Ubuntu. **EVY Permission
tests** type-checks the training scripts with ty, then runs them; CI fails if Python
discovers no tests or skips any. **EVY Rust Linux** and **EVY Rust macOS** each
fetch the classifier library (cached by its pin), then run Clippy, Nextest, and
doctests; the Linux leg also runs cargo-shear, builds the docs with rustdoc warnings as errors and measures test coverage (below). They restore a Rust build cache saved by runs on `dev`. **EVY Live (scripted model)** runs the live tests that need no Ollama on Ubuntu, and a nightly workflow runs the ones that need a model (see the live tests below). A separate CI step renders desktop screenshots using Mesa on Ubuntu and Metal
on macOS. This command generates the PNGs locally.

```sh
cargo test --locked -p evy-desktop --test screenshots
```

The command writes seven desktop scenes in `target/screenshots/` and seven approval
scenes in `training/permissions/artifacts/approvals/screenshots/`.

**Coverage.** On **EVY Rust Linux** the tests and the screenshots run instrumented by
[cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov), and two steps gate the job:

- **Coverage floor**: line coverage of the workspace must stay at or above `COVERAGE_FLOOR`
  in [`ci.yml`](.github/workflows/ci.yml), set to the measured share rounded down, minus one.
  Raise it as coverage grows.
- **Coverage of changed lines**: on a pull request,
  [diff-cover](https://github.com/Bachmann1234/diff_cover) requires that at least 80% of the
  measured lines it adds or changes run in a test. A pull request that changes no measured
  line passes.

Both write their report to the job summary. Coverage leaves out `tests/` folders, the
`test-support` crate, `src/bin/` and the desktop's `main.rs`: the `COVERAGE_IGNORE` pattern in
`ci.yml`. Adding a path to that pattern, in a reviewed pull request, is the only way around the
gates. To see coverage locally, install cargo-llvm-cov at the version "Install cargo tools"
pins (`cargo install cargo-llvm-cov --locked --version <version>`) and
`rustup component add llvm-tools`, then run the command below. It builds in
`target/llvm-cov-target/`, apart from your regular build, and writes
`target/llvm-cov/html/index.html`. CI also counts the screenshots test, so its total is a
little higher.

```sh
cargo llvm-cov nextest --workspace --locked --html \
  --ignore-filename-regex '(/tests/|/test-support/|/src/bin/|evy-desktop/src/main\.rs)'
```

**Mutation testing** is advisory and never blocks a merge.
[cargo-mutants](https://mutants.rs/) changes the code (an operator, a return value) and reports
each change, or mutant, that no test catches. On a pull request, **EVY Mutants (changed lines)**
mutates the Rust source lines the pull request changes and lists the missed mutants in its job
summary. Every week, [`mutants.yml`](.github/workflows/mutants.yml) mutates the files it names
(permission facts, grants and schedules) in parallel shards and uploads each shard's
`mutants.out` folder. To run the pull request check locally, install cargo-mutants at the
version `ci.yml` pins, commit your work and run the commands below. `--in-place` mutates your checkout and restores each file after its
mutant; in a copied tree, which is the default, the classifier tests cannot find
`target/classifier` and the unmutated baseline fails.

```sh
git diff origin/dev...HEAD -- ':(glob)crates/*/src/**/*.rs' > pr.diff
cargo mutants --in-place --in-diff pr.diff --test-tool nextest
```

**Dependencies.** **EVY Dependencies** ([`deps.yml`](.github/workflows/deps.yml)) runs
[cargo-deny](https://embarkstudios.github.io/cargo-deny/) with the rules in
[`deny.toml`](deny.toml), over the dependencies EVY builds for Apple silicon Macs and x86-64 and
Arm Linux. On every pull request it checks that each dependency has a licence from the `allow`
list (all compatible with shipping EVY under GPL-3.0-only), comes from crates.io, has no
wildcard version, and that `openssl-sys` and `native-tls` stay out: EVY uses rustls. Several
versions of one crate are allowed, because nearly all of them come from the GPUI and iroh trees,
which EVY cannot unify. Pushes to
`dev`, a daily run and manual runs also check the [RustSec](https://rustsec.org/) advisories: a
known vulnerability, a yanked version or an unmaintained direct dependency fails the run, and
GitHub emails the failure. Pull requests skip the advisories, so a newly published advisory
cannot turn an unrelated pull request red. To run every check locally, install cargo-deny at the
version `deps.yml` pins (`cargo install cargo-deny --locked --version <version>`) and run the
command below. Add a licence to `allow` only if it is compatible with GPL-3.0-only; ignore an
advisory only with an `ignore` entry whose reason says why it cannot affect EVY.

```sh
cargo deny --locked check
```

[Dependabot](.github/dependabot.yml) opens update pull requests every Monday, for releases at
least seven days old. [`dependabot-auto-merge.yml`](.github/workflows/dependabot-auto-merge.yml)
turns on auto-merge for each one, so it is squash-merged once the required checks pass and stays
open if one fails. It updates the Cargo dependencies (minor and
patch updates in one pull request, at most three open), the actions in the workflows and in
`.github/actions/rust-setup`, the toolchain in `rust-toolchain.toml` and the hook revisions in
`.pre-commit-config.yaml` (by hand, `prek update --freeze --cooldown-days 7` does the same).
`rust-version` in `Cargo.toml` is the pinned toolchain's minor
release (`1.100` for `1.100.1`): when a toolchain pull request moves to a new minor release,
raise it by hand in a follow-up pull request. A Biome hook update also needs the version in
`biome.json`'s `$schema` raised by hand, in a follow-up pull request. Everything else stays manual: `gpui-pre`, `gpui-kit`
and `agent-client-protocol-schema`, exact pins that move together (see `Cargo.toml`); the
hashed Python locks in `training/permissions/`, which Dependabot cannot read (it only reads
`.txt` requirement files), recompiled as the
[training README](training/permissions/README.md) shows; the npm, pipx and `install-action`
tool versions in the workflows; and the pins in `config/runtimes/*/install.json`,
`config/runtimes/toolchain.json`, `config/linux-test.json` and
`config/contracts/permission-classifier.json`.

The tests check for hardcoded values. Keep settings in [`config/`](config/), protocol and storage contracts in [`config/contracts/`](config/contracts/) and test data in [`config/fixtures/`](config/fixtures/).

Run each live suite serially. The first run downloads and builds Pi and Hermes once in `target/tmp/runtime-installs/`. Every live test shares that install and uses its own temporary data directory. The runtime and engine tests need Ollama serving the configured model for your platform, with the configured context window (`EVY_OLLAMA_CONTEXT_LENGTH`): `live_engine` fails when Ollama serves another. When none answers at a loopback address, EVY starts one with that window.

```sh
cargo test --locked -p evy-host --test live_pi --test live_hermes --test live_engine -- --ignored --test-threads=1
```

The tool and approval tests use a scripted model and need no Ollama. `live_tools` also checks, from the request Pi sends, that Pi sends a prompt beyond its former 32,768-token window whole; no test checks that the real model reads that far. The browser tests in `live_browser` also need Chrome and Edge in `/Applications`. Each one starts a throwaway headless browser on a new profile in the test's temporary folder, never your own, and only visits local test sites. When it ends, the browser, its tool server and the profile are gone.

```sh
cargo test --locked -p evy-host --test live_tools --test live_approvals --test live_hermes_files --test live_browser -- --ignored --test-threads=1
```

**Live tests in CI.** **EVY Live (scripted model)** in [`ci.yml`](.github/workflows/ci.yml) runs
`live_tools`, `live_approvals` and `live_hermes_files` on every push to `dev` and on every pull
request that changes `crates/`, `runtimes/`, `config/`, `Cargo.toml`, `Cargo.lock`,
`rust-toolchain.toml`, `scripts/fetch-classifier.sh` or `.github/`. On other pull requests it
passes without running them. The first run that finishes installing Pi and Hermes for a set of
pins (`config/runtimes/toolchain.json` and the install recipes) saves them as a workflow artifact
named for those pins, and later runs restore it instead of downloading the runtimes again, which
can meet HTTP 429 from `codeload.github.com`. A pull request takes the newest artifact any run of
this repository's own code made; a run on `dev` takes only one that `dev` made. EVY checks a
restored install as it checks its own and rebuilds one made for other pins. Only a run with no
artifact for its pins downloads the runtimes; an artifact is kept for seven days, so that
happens at least weekly. `live_browser` runs only on a Mac: its throwaway
browser starts Chrome and Edge from their macOS paths.

Every night, [`nightly.yml`](.github/workflows/nightly.yml) runs `live_pi`, `live_hermes` and
`live_engine` on Ubuntu, on the runner's CPU, with the small model and the Ollama version that
`config/linux-test.json` pins. It installs Ollama and stops the service the installer starts.
EVY then starts Ollama itself and downloads the model, which the workflow caches. A failed
scheduled run adds a comment with the run's link to the open issue labelled `nightly`, or opens
one. A later passing run leaves the issue open: close it once the cause is fixed. `live_intent`
and `live_page_subject` (below) stay manual.

The intent benchmark uses the agent's model for this platform (`qwen3.5:9b-mlx` on macOS, `qwen3.5:9b` on Linux, or `EVY_MODEL`). The benchmark prints scores and writes one JSON line per case under `training/permissions/artifacts/intent/`. It fails if that model is missing, if a positive control misses an expected check, if coverage is granted where none is expected, or if a prohibition is extra or missed.

```sh
cargo test --locked -p evy-host --test live_intent -- --ignored --test-threads=1 --nocapture
```

The page-subject test asks the same model to name 72 fictional sites from their address and title. `EVY_PAGE_SPLIT` picks the half: `tune` to work on the prompt, `final` for the held-out half. It prints every miss and the delays, and fails if a bank or password page would go ahead without a question.

```sh
EVY_PAGE_SPLIT=final cargo test --locked -p evy-host --test live_page_subject -- --ignored --nocapture
```

The host replay puts every operation in `config/fixtures/host/permissions.json` and `permission-capture.json` through the rules alone and through the rules with the classifier, and every step of `training/permissions/tests/permission_replays.json` through the rules with the classifier, and compares the counts with `config/fixtures/host/host-replay.json`. It runs with the default tests once `scripts/fetch-classifier.sh` has fetched the library. The cost measurement (time per step, first start, memory) is ignored by default and runs on its own:

```sh
cargo test --locked -p evy-host --lib classifier::replay
cargo test --release --locked -p evy-host --lib classifier::replay::classifier_cost -- --ignored --nocapture
```

`--no-fail-fast` runs every live binary even when one fails.

### Test on Linux

`scripts/linux-test.sh <ubuntu|arch> [--live] [--clean]` builds EVY in an Ubuntu or Arch container and runs the tests there. You only need Docker and `jq` on your machine.

```sh
scripts/linux-test.sh ubuntu
scripts/linux-test.sh arch
```

The default run executes Nextest, doctests, `cargo clippy` and the screenshot command inside the container. Nextest uses the logical CPUs the container gives its process. It needs about 15 GB of disk per distro. Results land in `target/linux-test/<distro>/`. On Apple silicon, Arch runs under emulation, so it is slow.

```sh
scripts/linux-test.sh ubuntu --live
```

`--live` also runs the live tests and checks that the window opens. It runs `live_pi`, `live_hermes` and `live_engine` on the small model `config/linux-test.json` pins, and `live_tools`, `live_approvals` and `live_hermes_files` on the scripted model. `live_browser` is left out: the image has no Chrome or Edge, and the test starts them from their macOS paths. It adds the runtime installs and a 2 GB model.

```sh
scripts/linux-test.sh ubuntu --clean
```

`--clean` removes that distro's volumes and image, then exits. The shared model volume stays. It cannot be combined with `--live`.

## Explore the design

- [Vision](docs/vision.md) explains what people should be able to do with EVY and what they control.
- [Roadmap](docs/roadmap.md) sets out the seven milestones and how to tell when each is complete.
- [Phase 1 user experience](docs/phase_1.md) walks through installation, device pairing and everyday requests.
- [Phase 1 technical design](docs/phase_1_specs.md) describes how devices run tasks and keep conversations in sync.
- [Desktop architecture](docs/architecture.html) explains how the desktop app works, including the [permission rules](docs/architecture.html#permission-rules), [gate protocol](docs/architecture.html#permission-protocols) and [permission classifier](docs/architecture.html#classifier).
- [Tools and protocols](docs/tools.md) records the options under consideration and the questions still open.
