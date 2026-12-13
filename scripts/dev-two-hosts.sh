#!/usr/bin/env bash
# Launch two EVY hosts on this Mac, wired as mutual peers. Names, data directories, runtimes,
# the loopback address and sync ports come from config/dev.json; EVY_A_SYNC_PORT and
# EVY_B_SYNC_PORT override the ports (see .env.example).
# Each host is given the other's host ID (--peer) and static loopback address (--peer-addr), so
# they connect without mDNS or relays. Ctrl-C (or SIGTERM) asks both to shut down gracefully and
# waits until both have exited. Extra arguments are passed to both hosts (e.g. --fullscreen).
set -euo pipefail

cd "$(dirname "$0")/.."
CONFIG=config/dev.json

# One value from the config, read by macOS's JSON parser. Nothing read here is ever evaluated.
config() {
    plutil -extract "$1" raw -o - "$CONFIG"
}

fail() {
    echo "dev-two-hosts: $*" >&2
    exit 1
}

# Values reach the command line only as quoted arguments; refuse anything unusual anyway.
plain() {
    [[ "$2" =~ ^[A-Za-z0-9._/-]+$ ]] || fail "$1 must be a plain name or path, not '$2'"
}

port() {
    [[ "$2" =~ ^[0-9]+$ ]] && ((10#$2 >= 1 && 10#$2 <= 65535)) ||
        fail "$1 must be a port number from 1 to 65535, not '$2'"
}

PACKAGE=$(config package) && plain package "$PACKAGE"
BIN=$(config binary) && plain binary "$BIN"
LOOPBACK=$(config loopback)
[[ "$LOOPBACK" =~ ^[0-9.]+$|^[0-9a-fA-F:]+$ ]] || fail "loopback must be an IP address, not '$LOOPBACK'"
RELAY_FLAGS=()
[ "$(config relay)" = true ] || RELAY_FLAGS=(--no-relay)
[ "$(config hosts)" = 2 ] || fail "$CONFIG must describe exactly two hosts"

A_NAME=$(config hosts.0.label) && plain "host A label" "$A_NAME"
B_NAME=$(config hosts.1.label) && plain "host B label" "$B_NAME"
A_DIR=$(config hosts.0.data_dir) && plain "host A data_dir" "$A_DIR"
B_DIR=$(config hosts.1.data_dir) && plain "host B data_dir" "$B_DIR"
A_PORT=${EVY_A_SYNC_PORT:-$(config hosts.0.sync_port)} && port EVY_A_SYNC_PORT "$A_PORT"
B_PORT=${EVY_B_SYNC_PORT:-$(config hosts.1.sync_port)} && port EVY_B_SYNC_PORT "$B_PORT"
runtime_flags() {
    local runtime
    runtime=$(config "hosts.$1.runtime")
    [ -z "$runtime" ] && return
    plain "host runtime" "$runtime"
    printf '%s\n' --runtime "$runtime"
}
A_RUNTIME=() B_RUNTIME=()
while IFS= read -r arg; do A_RUNTIME+=("$arg"); done < <(runtime_flags 0)
while IFS= read -r arg; do B_RUNTIME+=("$arg"); done < <(runtime_flags 1)

cargo build -p "$PACKAGE"

A_ID=$("$BIN" --data-dir "$A_DIR" --print-id)
B_ID=$("$BIN" --data-dir "$B_DIR" --print-id)
echo "host $A_NAME: $A_ID ($A_DIR, sync $LOOPBACK:$A_PORT)"
echo "host $B_NAME: $B_ID ($B_DIR, sync $LOOPBACK:$B_PORT)"

# Output is prefixed per host; `$!` is still the evy process (the prefixer runs in a substitution).
"$BIN" --name "$A_NAME" --data-dir "$A_DIR" ${RELAY_FLAGS[@]+"${RELAY_FLAGS[@]}"} --sync-port "$A_PORT" \
    ${A_RUNTIME[@]+"${A_RUNTIME[@]}"} \
    --peer "$B_ID" --peer-addr "$B_ID=$LOOPBACK:$B_PORT" "$@" \
    > >(sed -u "s/^/[$A_NAME] /") 2>&1 &
A_PID=$!
"$BIN" --name "$B_NAME" --data-dir "$B_DIR" ${RELAY_FLAGS[@]+"${RELAY_FLAGS[@]}"} --sync-port "$B_PORT" \
    ${B_RUNTIME[@]+"${B_RUNTIME[@]}"} \
    --peer "$A_ID" --peer-addr "$A_ID=$LOOPBACK:$A_PORT" "$@" \
    > >(sed -u "s/^/[$B_NAME] /") 2>&1 &
B_PID=$!

stop() {
    echo "stopping both hosts (graceful; this can take a few seconds)…"
    kill -TERM "$A_PID" "$B_PID" 2>/dev/null || true
}
trap stop INT TERM

status=0
for pid in "$A_PID" "$B_PID"; do
    # `wait` returns early when a trapped signal arrives; keep waiting until the process is gone,
    # then collect its exit status (bash remembers it).
    while kill -0 "$pid" 2>/dev/null; do
        wait "$pid" 2>/dev/null || true
    done
    rc=0
    wait "$pid" 2>/dev/null || rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "host with pid $pid exited with status $rc"
        status=$rc
    fi
done
wait # the output prefixers
echo "both hosts exited"
exit "$status"
