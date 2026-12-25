#!/bin/sh
# The Node.js that Pi's own launcher finds in the data folder start-pi.sh names: it runs the one EVY
# checked, with the PATH start-pi.sh made, and neither Pi nor its commands see any of this.
set -eu

node=${EVY_PI_NODE_BIN:?}/node
PATH=${EVY_PI_PATH:?}
export PATH
unset XDG_DATA_HOME EVY_PI_NODE_BIN EVY_PI_PATH
exec "$node" "$@"
