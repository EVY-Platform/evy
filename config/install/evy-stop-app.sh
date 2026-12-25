#!/bin/sh
# Ends every process of this account that was started from the folder of an app, and waits until none is
# left. One that does not end in time is an error.
#
#   sh -c <this text> evy-stop-app <app> <seconds>
set -eu
app=$1 left=$2

while pgrep -U "$(id -u)" -f "^$app/" >/dev/null; do
    if [ "$left" -le 0 ]; then
        echo "$app still runs" >&2
        exit 1
    fi
    # One may start another before it ends.
    pkill -U "$(id -u)" -f "^$app/" || [ $? -eq 1 ]
    left=$((left - 1))
    sleep 1
done
