# EVY desktop host

The desktop host is the first runnable piece of EVY: a macOS app (`evy`) that chats with a local model through one of two agent runtimes, Pi or Hermes, each running in Docker. I can switch between them in the middle of a chat, and two hosts can keep the same chats in sync.

This page covers how to run it, how to test it, and what is still a stand-in. The design is in [the v1 plan](plans/2026-12-11-desktop-host-v1.md).

## Prerequisites

- **macOS on Apple silicon.**
- **Docker.** Use an engine that provides `host.docker.internal` access to macOS loopback. EVY looks for `docker` in `EVY_DOCKER`, then `PATH`, then `~/.kiri/bin/docker`, `/usr/local/bin/docker` and `/opt/homebrew/bin/docker`. EVY builds the runtime images (`evy-runtime-pi:1.8.0-69377cb5`, `evy-runtime-hermes:1.0.0-2e0157dd-mcp`) the first time each runtime starts.
- **Ollama with the model.**

  ```sh
  brew install ollama
  ollama pull qwen3.5:2b-mlx
  ```

  If Ollama is not running, EVY starts `ollama serve` itself with `OLLAMA_CONTEXT_LENGTH=65536` and pulls the model if it is missing. If I start Ollama myself, I start it with the same setting (`OLLAMA_CONTEXT_LENGTH=65536 ollama serve`) because Hermes expects a 64K context.
- **Rust.** `rust-toolchain.toml` pins the toolchain (1.100.1). `rustup` installs it on the first `cargo` command.

## Run one host

```sh
cargo run -p evy-desktop -- --name A --data-dir target/dev-hosts/a
```

Without `--data-dir`, the data lives in `~/Library/Application Support/EVY/default`. The window opens straight away and shows progress while the runtime starts. I can send once the header says "Ready · qwen3.5:2b-mlx".

Double-click the chat header or blank space to fit the window between the menu bar and Dock. Double-click again to restore the previous size. Drag the divider beside the chat list or the debug panel to resize it.

| Flag | What it does |
| --- | --- |
| `--name <name>` | Name in the window title and shown to peers. |
| `--data-dir <path>` | Data directory (also `EVY_DATA_DIR`). Only one host can use a directory at a time. |
| `--runtime pi\|hermes` | Runtime to start with. The choice is saved. |
| `--peer <host id>` | Allowlist a peer host. Repeatable. |
| `--peer-addr <host id>=<ip:port>` | A peer's known sync address. Also allowlists it. Repeatable. |
| `--sync-port <port>` | Bind sync to a fixed UDP port on all interfaces (default: a random port). |
| `--no-relay` | No relay servers: mDNS and known addresses only. |
| `--fullscreen` | Open in native full screen. |
| `--print-id` | Print this host's ID (creating its key if needed) and exit. |

To quit, I press ⌘Q, close the window, or send `SIGINT`/`SIGTERM` (for example Ctrl-C in the terminal). Each of these shows "Closing…" and stops the runtime gracefully. The window quits once the host has fully stopped, or after 20 seconds, whichever comes first. In the rare case it hits the 20 seconds, cleanup may still be running when it quits; the next start removes any container left behind. A host that cannot start, for example because another host already uses the data directory, prints why and exits with status 1.

## Run two hosts

```sh
scripts/dev-two-hosts.sh
```

The script builds once, reads both host IDs with `--print-id`, and starts:

- **A**: data dir `target/dev-hosts/a`, its saved runtime (Pi on first launch), sync on port 47101;
- **B**: data dir `target/dev-hosts/b`, Hermes (the script passes `--runtime hermes`), sync on port 47102.

Each host gets the other's ID (`--peer`) and loopback address (`--peer-addr`), so they connect within a second or two without relays. Output is prefixed `[A]` and `[B]`. Ctrl-C stops both gracefully and waits until both have exited. `EVY_A_SYNC_PORT` and `EVY_B_SYNC_PORT` change the ports. Extra arguments go to both hosts, for example `scripts/dev-two-hosts.sh --fullscreen`.

There is no separate one-host script: `cargo run -p evy-desktop -- …` already does that.

## What the debug panel shows

⌘D or the "Debug" button opens the panel on the right. Drag its left edge to resize it. Its sections scroll together, and the log is the last one.

- **Host**: name, host ID ("Copy my host ID"), data directory, app version, selected runtime, active turn.
- **Runtime**: kind and state, image, container, pinned versions, what the agent reported (name, version, protocol, capabilities), native session, context use, last turn time, restarts, start time, and "Restart runtime".
- **Model**: Ollama endpoint, state, whether this host started it, version, model, loaded, runner (`mlx`) and served context length.
- **Peers**: each allowlisted host with its state, network path, last sync and records sent and received, plus "Add peer".
- **Store**: conversations, turns, records, runtime sessions, and the last record held from each host.
- **Switch**: the switch in progress (from, to, step) or the last failed one.
- **Log**: the last 500 engine log lines. The panel follows new ones while it is scrolled to the end. The same lines are in `logs/host.log`.

## How switching and sync behave

The host keeps the canonical history of every chat. A runtime's own session is only a cache of it.

- **Switching** keeps the chat. When I pick the other runtime, EVY prepares it while the current one keeps answering, waits for a reply in progress to finish (I can stop it), stops the old runtime, then starts the new one. If the new one fails to start, EVY goes back to the old one. The next message in a chat that the new runtime has not seen imports the history into it first, so a code I told Pi is known to Hermes. A switch takes about 2–3 seconds once the image exists.
- **Sync** copies chats and finished replies between allowlisted hosts. Each reply shows its runtime, plus "from B" when it came from another host. A host that was offline catches up when it reconnects. Each host answers with its own runtime and model, and a chat can continue on either host. Replies that were stopped or failed are not recorded or synced.

## Schedule a prompt from chat

For example, ask "Every Sunday at 9 am, ask me a geography quiz question in this chat." EVY uses the host's time zone unless you name another one. Ask it to list, edit, pause, resume, remove or run a schedule. Both runtimes use the same schedule store, and the reply appears in the chat where the schedule was created. The schedules support one-time, hourly, daily and weekly prompts.

Keep EVY open on at least one host for automatic runs. When every host was closed, reopen EVY and choose **Run** or **Skip** for the missed occurrences. **Run** catches up with one run, however many were missed. The same applies when EVY was open but could not answer: one run covers the occurrences that came due meanwhile. Pausing, resuming or editing a schedule cancels a run that is still queued. Paired hosts exchange schedule changes and choose a host with a ready model to run each due prompt. During a network partition, each side may run an occurrence based on its own view of availability. Both peers need the schedule-enabled build to sync.

## Tests

Unit and integration tests (fake runtimes, no Docker or Ollama needed):

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Live tests need Docker, the runtime images and Ollama serving `qwen3.5:2b-mlx`. They are `#[ignore]` and must run one at a time:

```sh
cargo test -p evy-host --test live_pi --test live_hermes --test live_engine -- --ignored --test-threads=1
```

- `live_pi` and `live_hermes` test each adapter on its own: chat, history import and recall, cancel, stop and restart.
- `live_engine` runs the real engine. It covers a Pi chat, switching Pi → Hermes → Pi → Hermes while keeping a planted code, switching while a reply streams, two synced hosts (A on Pi, B on Hermes), an offline host catching up, one host quitting while the other is replying, quitting during a Hermes reply and then continuing the chat after a restart, killing a runtime (or only Hermes's ACP process) mid-reply, and `/api/ps` reporting the model on the `mlx` runner. Add `--nocapture` to see replies and timings. Each test checks that none of its `evy-` containers is left.
- `cargo test -p evy-host --test live_tools -- --ignored --test-threads=1` verifies the packaged Pi and Hermes MCP calls and a scheduled turn after a runtime switch. It uses a scripted model and needs Docker with port 11434 free.

## Screenshots

The views render offscreen with GPUI's Metal renderer, so no screen capture permission is needed:

```sh
cargo test -p evy-desktop --test screenshots            # fixture scenes
EVY_LIVE=1 cargo test -p evy-desktop --test screenshots # plus live scenes
```

- Fixture scenes go to `target/screenshots/`: `empty`, `streaming`, `debug-open`, `switching` and `fullscreen-debug` (1728×1117).
- Live scenes go to `target/screenshots/live/`. They come from two real hosts with real runtimes, synced on loopback:
  - `01-pi-reply`: a real reply on Pi;
  - `02-switching`: the switch to Hermes;
  - `03-hermes-continues`: Hermes continues the chat and recalls the code;
  - `04-debug-panel`, `04b-debug-panel-scrolled`, `04c-debug-panel-bottom`: the debug panel with real data;
  - `05-host-a`, `06-host-b`: both hosts showing the same chat, with B's reply marked "from B" on A.

The test prints each path.

## Data directory

```
host.lock                     one host per directory
secret.key                    host key (hex, mode 0600); the host ID is its public key
evy.db                        SQLite: records, chats, turns, settings, runtime sessions
sync.addr                     the sync addresses this host is bound to
logs/host.log                 engine log
logs/ollama.log               output of an `ollama serve` this host started
runtimes/pi/home/             Pi's home (config and sessions), mounted at /home/node/.pi
runtimes/pi/workspace/        mounted at /workspace
runtimes/hermes/data/         Hermes data (profile in profiles/evy/), mounted at /data
runtimes/hermes/workspace/    mounted at /workspace
```

Containers are named `evy-<first 8 characters of the host ID>-pi` and `-hermes`, so two hosts on one Mac never collide.

## Known limits and stand-ins

- **Peer allowlist instead of pairing.** Hosts trust each other because each has been given the other's ID (`--peer`, `--peer-addr` or "Add peer"). There is no invitation or approval step yet.
- **Tool profile.** Pi and Hermes can read the current time and manage EVY schedules through MCP. Scheduled prompts can read schedules and time. Replies use chat while channel linking is unavailable, and the host still declines native permission requests.
- **Ollama is shared and left running.** Two hosts on one Mac use the same Ollama. EVY starts it if needed but never stops it, so one host quitting does not stop the other.
- **Clocks are assumed in sync.** Turns are ordered by completion time, then ID.
- **Hermes imports.** Moving a chat into Hermes sends its whole history to the Hermes gateway in one import. Imports of about 300 turns (300 KB) are tested. Much longer chats are untested and may hit the gateway's limits or the 120-second import timeout. Old imported sessions stay in the Hermes profile.
- **A small local model.** `qwen3.5:2b-mlx` may miss a tool call. The packaged tool test exercises the same connection with deterministic model output.
- **Quitting while a peer is gone.** When the other host has already quit, closing the sync endpoint can wait about 3 seconds. The log then shows "the endpoint did not close in time". This is harmless.
- **Terminal only.** Launched from Finder, the app would not have the shell's `PATH`. The Docker and Ollama lookups cover the usual install locations, but v1 is run from a terminal.

## macOS permissions

None are required. If two hosts run on different machines, macOS may ask for **Local Network** access the first time mDNS discovery runs. Hosts on the same Mac use loopback addresses. Capturing real on-screen windows, as opposed to the offscreen screenshots above, needs **Screen Recording**.
