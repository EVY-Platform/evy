# Hermes: a version command that does not go online

DRAFT, not posted. Target: `NousResearch/hermes-agent`. Evidence: Hermes 1.1.1, `print_fast_version_info` in `hermes_cli/_startup_fast.py` and `check_for_updates` in `hermes_cli/source_check.py`, read and run on macOS.

**What happens.** `hermes --version` prints the version and the install folder at once, and then looks online for a newer version before it ends. In a `HERMES_HOME` that has its dependencies it prints nothing before that. The answer is kept in the `HERMES_HOME`, so in a new one it always goes online. On a slow connection the command took longer than 60 seconds. `updates.check: false` in `config.yaml` turns the check off, but that file is the user's.

**Why it is a problem.** A program that starts Hermes for its user asks for the version first. It then waits for a network it does not need, and cannot tell a slow one from a Hermes that does not run.

**Ask.** A flag that prints the version alone, without the check. `hermes acp --version` does this in 1.1.1, but needs the dependencies of a `HERMES_HOME` and does not say where Hermes is installed.

**What EVY does.** Once Hermes has printed the line EVY needs, the command gets 5 seconds more to end, and is then ended (`check_settle_ms` in `config/timing.json`, `printed_line` in `crates/evy-host/src/deps/command.rs`). In its own `HERMES_HOME`, EVY checks the dependencies with `hermes acp --version`. When the flag exists, EVY passes it in `config/install/hermes.json` and `config/runtimes/hermes/launch.json`.
