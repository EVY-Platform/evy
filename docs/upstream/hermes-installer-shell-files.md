# Hermes: an installer flag that leaves the shell's files alone

DRAFT, not posted. Target: `NousResearch/hermes-agent`. Evidence: `https://hermes-agent.nousresearch.com/install.sh` as served on 25 December 2026 (Hermes 1.1.1), read and run on macOS and Linux with an empty home.

**What happens.** The installer puts its launchers in `~/.local/bin` and then adds a line that puts this folder on `PATH` to the login shell's files: `.zshrc` and `.zprofile`, `.bashrc` and `.profile`, or fish's `config.fish` (`wire_shell_path`). A file that sets it already is left as it is. No flag turns this off, `--skip-setup` and `--non-interactive` included.

**Why it is a problem.** A program that installs Hermes for its user starts it by its full path. It does not need the line, and changes files the user did not ask it to change.

**Ask.** A flag such as `--no-modify-path`, as rustup's and uv's installers have.

**What EVY does.** It runs the installer unchanged and lets it add the line; the owner accepted this on 25 December 2026. When the flag exists, EVY passes it in `config/install/hermes.json`.
