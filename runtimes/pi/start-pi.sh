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
data_home=${EVY_PI_DATA_HOME:?}
export HOME PATH
# WORKAROUND(docs/upstream/pi-launcher-prefers-its-own-node.md): the launcher of Pi's installer puts
# the Node.js of this data folder before the one EVY checked, however old it is. What it finds there
# (node-for-pi.sh) runs that one.
if grep -q pi-node/current/bin "$program"; then
    XDG_DATA_HOME=$data_home
    EVY_PI_PATH=$PATH
    export XDG_DATA_HOME EVY_PI_PATH
else
    unset EVY_PI_NODE_BIN
fi
unset EVY_PI_PROGRAM EVY_PI_DATA_HOME EVY_OWNER_HOME EVY_OWNER_PATH NODE_ENV NPM_CONFIG_OFFLINE
# WORKAROUND(docs/upstream/pi-mcp-adapter.md): the adapter never starts a server again whose first
# start failed, and its own `mcp` tool can stay in the model's list.
servers=$PI_CODING_AGENT_DIR/mcp-cache.json
if grep -qs '"discoveryFailed":true' "$servers"; then
    rm -f "$servers"
fi
exec "$program" "$@" --exclude-tools mcp
