# Pi: let the installer install Node.js without a terminal

DRAFT NOTES, not posted, and not postable as written: Pi's `CONTRIBUTING.md` wants issues in one's own voice (see [the other requests](pi-and-pi-acp-requests.md)). Evidence: `https://pi.dev/install.sh` as served on 25 December 2026, read and run on macOS and Linux with an empty home.

**What happens.** Pi's installer needs Node.js 22.19.0 or newer and npm. When they are missing it can install them, in `~/.local/share/pi-node`, but it asks first, on `/dev/tty`. Without a terminal it stops: "No terminal detected; install Node.js 22.19.0 or newer and npm, then run this installer again."

**Why it is a problem.** A program that installs Pi for its user, or a script, has no terminal to answer on, and no flag or variable gives the answer.

**Ask.** A flag or a variable that means yes, such as `PI_INSTALL_NODE=1`.

**What EVY does.** It installs Node.js first (`config/install/node.json`): the newest long-term release from `nodejs.org`, checked against the sums published beside it, in the folder Pi's installer uses, with the same `current` link. When the ask lands, Pi's own installer can do that, but `pi-acp` and the browser server need the same Node.js.
