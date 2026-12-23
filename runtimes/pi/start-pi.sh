#!/bin/sh
# Starts Pi for pi-acp (PI_ACP_PI_COMMAND) with the owner's HOME and PATH. pi-acp can only keep its
# session map under HOME, so EVY moves HOME for pi-acp alone. Pi finds its settings, sessions and
# sign-ins through PI_CODING_AGENT_DIR: without it Pi would use the owner's own ~/.pi, so nothing
# starts. The variables are `launch.env` of config/runtimes/pi/install.json.
set -eu

: "${PI_CODING_AGENT_DIR:?}"
node=${EVY_PI_NODE:?}
cli=${EVY_PI_CLI:?}
for file in "$node" "$cli"; do
    if [ ! -f "$file" ]; then
        echo "EVY cannot start Pi: $file is missing" >&2
        exit 127
    fi
done
HOME=${EVY_OWNER_HOME:?}
PATH=${EVY_OWNER_PATH:?}
export HOME PATH
unset EVY_PI_NODE EVY_PI_CLI EVY_OWNER_HOME EVY_OWNER_PATH NODE_ENV NPM_CONFIG_OFFLINE
exec "$node" "$cli" "$@"
