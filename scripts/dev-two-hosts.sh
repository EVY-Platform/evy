#!/usr/bin/env bash
# Launch two EVY hosts on this Mac, wired as mutual peers:
#   A: data dir target/dev-hosts/a, saved runtime (Pi on first launch), sync on 127.0.0.1:$EVY_A_SYNC_PORT (default 47101)
#   B: data dir target/dev-hosts/b, Hermes, sync on 127.0.0.1:$EVY_B_SYNC_PORT (default 47102)
# Each host is given the other's host ID (--peer) and static loopback address (--peer-addr), so
# they connect without mDNS or relays. Ctrl-C (or SIGTERM) asks both to shut down gracefully and
# waits until both have exited. Extra arguments are passed to both hosts (e.g. --fullscreen).
set -euo pipefail

cd "$(dirname "$0")/.."
A_DIR=target/dev-hosts/a
B_DIR=target/dev-hosts/b
A_PORT=${EVY_A_SYNC_PORT:-47101}
B_PORT=${EVY_B_SYNC_PORT:-47102}

cargo build -p evy-desktop
BIN=target/debug/evy

A_ID=$("$BIN" --data-dir "$A_DIR" --print-id)
B_ID=$("$BIN" --data-dir "$B_DIR" --print-id)
echo "host A: $A_ID ($A_DIR, sync 127.0.0.1:$A_PORT)"
echo "host B: $B_ID ($B_DIR, sync 127.0.0.1:$B_PORT)"

# Output is prefixed per host; `$!` is still the evy process (the prefixer runs in a substitution).
"$BIN" --name A --data-dir "$A_DIR" --no-relay --sync-port "$A_PORT" \
    --peer "$B_ID" --peer-addr "$B_ID=127.0.0.1:$B_PORT" "$@" \
    > >(sed -u 's/^/[A] /') 2>&1 &
A_PID=$!
"$BIN" --name B --data-dir "$B_DIR" --no-relay --sync-port "$B_PORT" --runtime hermes \
    --peer "$A_ID" --peer-addr "$A_ID=127.0.0.1:$A_PORT" "$@" \
    > >(sed -u 's/^/[B] /') 2>&1 &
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
