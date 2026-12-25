# Pi: a launcher that keeps the Node.js already on `PATH`

DRAFT, not posted. Target: Pi (`https://pi.dev/install.sh`). Evidence: the launcher `~/.pi/agent/bin/pi` that its installer wrote on 25 December 2026 (Pi 1.11.0), read and run on macOS.

**What happens.** The launcher puts `${XDG_DATA_HOME:-$HOME/.local/share}/pi-node/current/bin` in front of `PATH` whenever it holds a `node`, and only then starts Pi, whose first line is `#!/usr/bin/env node`. The folder is there once Pi's installer has ever installed Node.js.

**Why it is a problem.** A program that starts Pi with a Node.js of its own choice gets another one. The one in that folder can be older than Pi needs, since nothing updates it.

**Ask.** Put the folder behind `PATH`, or skip it when `PATH` already has a Node.js that is new enough.

**What EVY does.** `runtimes/pi/start-pi.sh` gives such a launcher an `XDG_DATA_HOME` that holds one program, `runtimes/pi/node-for-pi.sh`. It runs the Node.js EVY checked and takes the variable out again. When the launcher changes, both go.
