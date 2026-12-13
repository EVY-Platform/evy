# EVY configuration

EVY works with no configuration at all. Every setting has a packaged default in `config/`. A few machine-dependent settings can be overridden with environment variables. This page lists those variables, explains how EVY resolves them and how to add a new setting.

## How EVY resolves its configuration

The desktop app reads its environment once, at launch, and builds one immutable configuration snapshot:

1. A command-line flag wins, for example `--data-dir`.
2. Otherwise an environment variable from the table below.
3. Otherwise the packaged default.

EVY checks the whole snapshot before it creates a directory, opens the database, binds a listener or starts a process. An invalid value stops EVY with a message that names the variable and the expected shape. The message never repeats the value, which could hold a password.

EVY only reads the variables listed below. It never loads a `.env` file. [`.env.example`](../.env.example) shows every variable with its default; it is generated from `config/env.json`. To use a variable, export it in the shell that starts EVY, then restart EVY. A change takes effect on the next start. Unset the variable and restart to go back to the default.

Both runtime profiles, the debug panel, the tool URLs and the model requests all come from the same snapshot. EVY regenerates the Pi and Hermes profiles on every start, so you never edit them by hand.

## Environment variables

| Variable | Default | Effect |
| --- | --- | --- |
| `EVY_DOCKER_HOSTNAME` | `host.docker.internal` | Host name or IP address a runtime container uses to reach this Mac. Used for the MCP tool server and for the container's Ollama URL. Independent of Docker's own `DOCKER_HOST`. |
| `EVY_OLLAMA_URL` | `http://127.0.0.1:11434` | Origin of the Ollama service EVY talks to: scheme, host and port, no path. |
| `EVY_DOCKER_OLLAMA_URL` | derived | Complete base URL, ending in `/v1`, that both runtime containers use for the model. Overrides the derived URL for the profiles only. |
| `EVY_ALLOW_CUSTOM_GATEWAY` | `false` | Set to `1` to trust an `EVY_DOCKER_HOSTNAME` outside the packaged aliases and private addresses. |
| `EVY_MODEL` | `qwen3.5:2b-mlx` | Ollama model used by the model manager, both runtimes, the debug panel and imported history. |
| `EVY_OLLAMA_CONTEXT_LENGTH` | `65536` | Context a managed Ollama serves and Hermes is configured with. Hermes needs at least 64,000 tokens. |
| `EVY_PI_CONTEXT_LENGTH` | `32768` | Context window Pi plans for. It must fit within `EVY_OLLAMA_CONTEXT_LENGTH` and leave room for Pi's output and compaction budgets. |
| `EVY_DATA_DIR` | `~/Library/Application Support/EVY/default` | Host data directory. `--data-dir` wins. |
| `EVY_DOCKER` | none | Docker executable, tried before `PATH` and the usual install locations. |
| `EVY_OLLAMA` | none | Ollama executable, tried before `PATH` and the usual install locations. |
| `HOME` | system | Locates the default data directory and a user-local Docker. |
| `PATH` | system | Searched for the Docker and Ollama executables. |

Three more variables are for development only. The host ignores them, but EVY still validates them, so a bad value is reported early:

| Variable | Default | Effect |
| --- | --- | --- |
| `EVY_A_SYNC_PORT` | `47101` | Sync port of host A in `scripts/dev-two-hosts.sh`. |
| `EVY_B_SYNC_PORT` | `47102` | Sync port of host B in `scripts/dev-two-hosts.sh`. |
| `EVY_LIVE` | `false` | Set to `1` to make the screenshot harness also render scenes from two real engines. Needs Docker and Ollama. |

### How the container URL is derived

Without `EVY_DOCKER_OLLAMA_URL`, EVY derives the URL both runtimes use from `EVY_OLLAMA_URL`:

- A loopback origin (`127.0.0.1`, `localhost` or `[::1]`) is reached through `EVY_DOCKER_HOSTNAME`, on the same scheme and port, plus `/v1`.
- Any other origin is used as it is, plus `/v1`.

The MCP tool server always binds loopback on a port the system assigns. Containers reach it through `EVY_DOCKER_HOSTNAME` on that port. Its port and token change on every start and cannot be configured.

### Which Ollama EVY manages

EVY only manages a local Ollama: a loopback origin over `http`. For that origin, EVY starts `ollama serve` when nothing answers and downloads a missing model.

Any other origin is managed by someone else. EVY never starts it, never downloads into it and never follows a redirect to another origin. When it is unreachable or lacks the model, the debug panel shows why. A remote origin must use `https`.

### Trusted gateways

By default `EVY_DOCKER_HOSTNAME` accepts the Docker Desktop and Podman aliases `host.docker.internal` and `host.containers.internal`, private IPv4 addresses (for example `192.168.65.254`) and unique-local IPv6 addresses. Wildcard addresses and loopback addresses are refused: inside a container, loopback is the container itself.

Any other host name needs `EVY_ALLOW_CUSTOM_GATEWAY=1`. EVY then logs a warning, because each runtime sends its MCP bearer token to that gateway over plain HTTP. Only use a gateway you trust.

An explicit `EVY_DOCKER_OLLAMA_URL` may use `http` only towards a trusted gateway. Otherwise it must use `https`.

## Examples

Use the defaults:

```sh
cargo run -p evy-desktop
```

Use Podman's gateway alias:

```sh
export EVY_DOCKER_HOSTNAME=host.containers.internal
cargo run -p evy-desktop
```

Run Ollama on another local port:

```sh
OLLAMA_HOST=127.0.0.1:21434 OLLAMA_CONTEXT_LENGTH=65536 ollama serve
export EVY_OLLAMA_URL=http://127.0.0.1:21434
cargo run -p evy-desktop
```

Both profiles then use `http://host.docker.internal:21434/v1`. With `EVY_DOCKER_HOSTNAME=host.containers.internal` as well, they use `http://host.containers.internal:21434/v1` and the tools use `http://host.containers.internal:<port>/mcp`.

Give the containers an explicit model URL, leaving the tool server alone:

```sh
export EVY_DOCKER_OLLAMA_URL=http://host.docker.internal:21434/v1
```

Point `EVY_OLLAMA_URL` at the same Ollama. EVY cannot tell from two different URLs whether they reach the same service.

Choose another local model:

```sh
ollama pull llama3.2:3b
export EVY_MODEL=llama3.2:3b
```

EVY downloads a missing model itself when it manages Ollama. After a model change, each chat's cached runtime session is discarded and the chat is imported again from EVY's own history on its next turn. The history itself never changes.

### Failures

```text
$ EVY_OLLAMA_URL=http://0.0.0.0:11434 cargo run -p evy-desktop
evy: invalid configuration: EVY_OLLAMA_URL must name a reachable host, not a wildcard address (an origin such as http://127.0.0.1:11434)

$ EVY_DOCKER_HOSTNAME=gateway.lan cargo run -p evy-desktop
evy: invalid configuration: EVY_DOCKER_HOSTNAME is outside the trusted Docker and Podman gateways; set EVY_ALLOW_CUSTOM_GATEWAY to trust it

$ EVY_PI_CONTEXT_LENGTH=131072 cargo run -p evy-desktop
evy: invalid configuration: Pi's context of 131072 tokens exceeds the 65536 tokens Ollama serves (check EVY_OLLAMA_CONTEXT_LENGTH and EVY_PI_CONTEXT_LENGTH)
```

## Where each value lives

| Resource | Owns |
| --- | --- |
| `config/host.json` | Host name, data directory and its layout, runtime fallback, tool server bind address. |
| `config/model.json` | Ollama origin, model id and label, context budgets, model manager timings, Ollama executable search. |
| `config/docker.json` | Default gateway and the gateway policy, the container workspace, Docker executable search, the environment of `docker` invocations, their timeouts and how much of their output a log keeps. |
| `config/tools.json` | Tool server request limits and queue depth. |
| `config/engine.json` | Engine timings: runtime restart backoff, stop and shutdown waits, snapshot refresh, chat title length, tool activity cap. Scheduler tick, grace periods, host ranking thresholds and the power and memory probes. ACP timeouts and payload limits. Store feed capacity and busy timeout. |
| `config/sync.json` | Sync settings: the address a fixed `--sync-port` binds, mDNS service name, catch-up page size, dial, hello and shutdown timeouts, reconnect backoff. |
| `config/dev.json` | The two-host development launcher: package and binary, loopback address, relay mode, and each host's label, data directory, runtime and sync port. `scripts/dev-two-hosts.sh` reads it with `plutil` and never evaluates it. |
| `config/env.json` | The allowlisted environment variables, their types and the setting each one overrides. |
| `config/desktop.json` | The desktop app: window size, minimum size, placement cascade, title bar and title format; window chrome clicks and drag threshold; key bindings, shortcut hints and menus; theme mode, palette, selection colour, base font size, radius, mono font, text sizes, spacing scale (in rems), border width and status dot; column widths and their minimums, divider and header height, chat content width; per-view sizes for the sidebar, chat (switcher, bubble, reply, composer lines and paddings) and debug panel (log cap, follow threshold, copy feedback); month labels, age units and cutoffs, clock and timestamp formats, thousands grouping, duration formats; the shutdown cap; the engine's tokio worker threads, thread name and shutdown timeout. Typed and validated in `crates/evy-desktop/src/settings.rs`; packaged defaults, not environment settings. |
| `config/contracts/` | Fixed protocol and storage values that must never vary per machine: MCP identity, route and tool declarations; JSON-RPC codes and ACP methods; the sync ALPN, frame bound and close codes; record limits and fixed titles; settings keys, pragmas and run ranks; schedule prompt and recurrence steps; runtime labels and container names; Pi and Hermes session formats; file modes; Ollama API paths; session identity metadata. `store.sql`, `schedules.sql` and `schedule-queries.sql` hold the schema and the rank-sensitive queries. |
| `config/runtimes/{pi,hermes}/` | Native Pi and Hermes profile templates and Pi's system prompt. They hold no value the settings own: EVY adds the model, URLs, context and tool server when it renders them. `image.json` holds each runtime image's pinned versions, commits, digests, download locations, paths and entrypoint. `lifecycle.json` holds each runtime's start, stop and import timings and its session id limit. |
| `config/fixtures/` | Independent expected values for tests. `fixtures/host/compat/` holds goldens recorded from the starting revision: MCP responses, sync frame bytes, Pi session files, Hermes imports, schedule semantics, the schema and a legacy database. |

The Rust entry point is `crates/evy-host/src/config.rs`. Its `defaults`, `operational`, `environment` and `endpoints` modules load the resources, read the allowlisted environment and validate and derive URLs. `runtime/profiles.rs` renders the runtime profiles. The resources are embedded at compile time, so a packaged binary never reads them from the working directory.

## Adding a setting

1. Put the default in the resource that owns its meaning. A value shared by several components lives once and is derived elsewhere.
2. Add a typed field to that resource's struct in `config/defaults.rs`. Unknown and missing fields are rejected, so a typo fails the build's tests.
3. Expose it through `Settings` and pass only that value to the component that uses it. Components never read the environment or the resources themselves.
4. If the setting depends on the machine, add an entry to `config/env.json` and a target in `EnvTarget`, then regenerate `.env.example`:

   ```sh
   cargo test -p evy-host --test configuration -- --ignored write_env_example
   ```

   Document the variable in the table above. A test fails if either step is missed.
5. Add the expected value to the relevant fixture under `config/fixtures/`.

Never make a protocol identifier, file mode, wire limit or SQL value an environment setting.

Operational values such as timeouts, retry delays, page sizes and buffer capacities live in `engine.json`, `sync.json`, the `timing` section of `docker.json` and each runtime's `lifecycle.json`. They are typed in `config/operational.rs`. Durations are written in milliseconds with an `_ms` suffix. They are packaged defaults, not environment settings: `Settings::validate` refuses zero durations and counts and inconsistent pairs such as a minimum above its maximum, and names the setting at fault. Tests narrow them per host with `Settings::with_operational`.

## Contracts

A contract is a value that other programs or older data depend on: a peer running another EVY version, a database on disk, Pi or Hermes. Contracts live in `config/contracts/` and are typed in `crates/evy-host/src/contracts.rs`. They are never environment settings. Each is validated when first used, and the `contracts_*` tests force them all, so a malformed contract fails `cargo test`:

- Every MCP tool declares one `action`, and every handler must be declared exactly once. Unknown actions are rejected. Which tools may change schedules is still decided in Rust.
- Named queries in `schedule-queries.sql` must all be present, once each. A queued run is spelled `rank=0`, matching `run_ranks.requested` and the partial index in `schedules.sql`, so SQLite can use the index.
- Enumerations stored or sent as text (record kinds, runtimes, schedule statuses, frequencies) take their names from their Rust variants.

The compatibility tests compare today's behaviour with the goldens in `config/fixtures/host/compat/`, recorded from the code before the migration. A failure there means peers, stored data or a runtime would see a change. If the change is deliberate, update the golden in the same commit and say why in the message. The import file Hermes receives now carries the gateway call, and the script reads the file path from its argument rather than `IMPORT_FILE`. The tests note both changes.

## Keeping values out of code

Handwritten code, tests included, holds no hand-assigned application value. A value that someone chose belongs to one of three owners:

- A setting in a resource under `config/`, when it may differ per machine or when changing it is a product decision. Examples are a timeout, a port, a model, a size or a colour.
- A contract under `config/contracts/`, when another program or stored data depends on it.
- A fixture under `config/fixtures/`, when it is test data: expected values, scenario prompts and replies, synthetic ids, narrowed test timings.

Code may still spell out control flow, indexing, intrinsic arithmetic (such as `* 2`, `- 1` or the 1000 in a seconds conversion), type and API syntax, and diagnostic prose. A fallback literal inside an environment lookup counts as a value, as does `#[arg(default_value = ...)]`.

`cargo test -p evy-host --test constant_policy` enforces the checks that syntax can decide. It walks every Rust source, shell script, Python script and Dockerfile under `crates/`, `scripts/` and `runtimes/`, and reports the path, line and rule for each:

| Rule | Catches |
| --- | --- |
| `named-constant` | A literal in a `const`, `static` or associated constant. |
| `endpoint` | A URL, an IPv4 address or a loopback host in a string. |
| `duration`, `capacity`, `ui-size` | A duration, channel capacity or GPUI length or colour built from literals only. |
| `clap-default` | A literal `default_value` or `default_value_t`. |
| `shell-fallback`, `python-default`, `docker-literal` | `${VAR:-literal}`, `.get(key, literal)` or `getenv(key, literal)`, and an `ARG` with a default, a literal `ENV` or a literal `FROM`. |

The rules, and the examples that pin what each one catches and leaves alone, are in `config/fixtures/host/constant_policy.json`. No file or test module is exempt. To change a rule, add an example for it first.

The checks cannot tell whether a number is an index or a product decision. Review each change with this list:

1. Would anyone ever want this number or string to be different? If so, it is a setting or a fixture, not code.
2. Does a peer, a database or a runtime rely on it? If so, it is a contract, and a change needs a golden update under `config/fixtures/host/compat/`.
3. Is it already defined somewhere? Derive it from that definition rather than copying it, for example a URL built from `MODEL.ollama_url`.
4. Is it test data? Put it in the test's fixture, loaded once into a `Fixture` struct, never inline in the test body.
5. Does a test need a real socket? Bind port 0 on the fixture's loopback address and keep the listener open, rather than picking a free port.

## Runtime images

Each runtime image is built from `runtimes/<kind>/Dockerfile`, a build template, and the inputs in `config/runtimes/<kind>/image.json`. Both are embedded in the host binary: EVY sends the Dockerfile to `docker build` on stdin with no build context, and passes every input as a `--build-arg`.

- Every `ARG` in the Dockerfile must have a value in `inputs`, and every input must be declared as an `ARG`. An `ARG` with a default is refused. The tests check both.
- An input may refer to another as `{NAME}`, or `{NAME|short}` for its first `abbreviation` characters. A list is joined with spaces and an object is passed as compact JSON, for example the Hermes install stamp.
- `tag`, `versions`, `entrypoint`, `command` and `container` use the same references. The adapters read their mount paths, the debug panel versions and the image tag from them, so a path or version is written once.
- The exec-form `ENTRYPOINT` and `CMD` cannot expand build arguments. The Dockerfile writes `{{entrypoint}}` and `{{command}}` instead and EVY fills them in from the resource.

The build digest is SHA-256 over the Dockerfile, without comments and blank lines, and the sorted build arguments. When it equals `baseline_digest` the image keeps its descriptive tag, for example `evy-runtime-pi:1.8.0-69377cb5`. Otherwise EVY appends the first `digest_abbreviation` digest characters to the tag, so a changed input always builds a new image instead of reusing an old one.

To change an image, change its inputs and the descriptor in `tag` together, for example a new version or commit. Then print the new digest, record it as `baseline_digest` and update `config/fixtures/host/images.json`:

```sh
cargo test -p evy-host --lib runtime::image::tests::print_digests -- --ignored --nocapture
```

Never record a new baseline under an unchanged tag: machines that already built that tag would keep the old image. Build both images under throwaway tags with `cargo test -p evy-host --lib docker -- --ignored --nocapture`.

## Updating a default deliberately

Fixtures under `config/fixtures/` are written independently of the resources so that an accidental change fails a test. When you change a default on purpose, update the matching fixture in the same commit and say why in the commit message. A model or provider change also changes the runtime identity digest, which re-imports cached sessions once on upgrade.

## Restoring the packaged behaviour

Unset every `EVY_*` variable and restart. Before rolling back to an older EVY after a model change, start the current version once on the default model, so the cached sessions are invalidated again for the old model. Older versions ignore the identity keys this version adds. EVY regenerates both runtime profiles on every start.
