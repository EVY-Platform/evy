#!/bin/sh
# Starts Pi for pi-acp (PI_ACP_PI_COMMAND) with the owner's HOME, and with the owner's PATH behind the
# folder of the Node.js that Pi runs on. pi-acp can only keep its session map under HOME, so EVY moves
# HOME for pi-acp alone. Pi finds its settings, sessions and sign-ins through PI_CODING_AGENT_DIR:
# without it Pi would use the owner's own ~/.pi, so nothing starts. The variables are `env` of
# config/runtimes/pi/launch.json.
set -eu

: "${PI_CODING_AGENT_DIR:?}"
program=${EVY_PI_PROGRAM:?}
node_bin=${EVY_PI_NODE_BIN:?}
for file in "$program" "$node_bin/node"; do
    if [ ! -f "$file" ]; then
        echo "EVY cannot start Pi: $file is missing" >&2
        exit 127
    fi
done
HOME=${EVY_OWNER_HOME:?}
PATH=$node_bin:${EVY_OWNER_PATH:?}
export HOME PATH
unset EVY_PI_PROGRAM EVY_PI_NODE_BIN EVY_OWNER_HOME EVY_OWNER_PATH NODE_ENV NPM_CONFIG_OFFLINE
exec "$program" "$@"
