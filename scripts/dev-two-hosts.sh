#!/usr/bin/env bash
# Launch two EVY hosts on this machine, wired as mutual peers. Labels, the data root, base port and
# runtimes come from config/dev.json and the loopback address from config/host.json. Host i
# syncs on base_port + i; EVY_<LABEL>_SYNC_PORT (EVY_A_SYNC_PORT, EVY_B_SYNC_PORT, see
# .env.example) overrides one host's port.
# Each host is given the other's host ID (--peer) and static loopback address (--peer-addr), so
# they connect without mDNS or relays. Ctrl-C (or SIGTERM) asks both to shut down gracefully and
# waits until both have exited. Extra arguments are passed to both hosts (e.g. --fullscreen).
#
# Sourcing this file defines `resolve_hosts` and `load_hosts` without building or launching
# anything.

EVY_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
DEV_CONFIG=$EVY_ROOT/config/dev.json
HOST_CONFIG=$EVY_ROOT/config/host.json

# jq is on PATH (`/usr/bin/jq` here, a package on Linux). Nothing read here is evaluated.
# Callers must `|| fail` outside the substitution: it runs in a subshell, and bash 3.2 does not
# exit on a failing assignment even with `set -e`.
require_jq() {
    command -v jq >/dev/null || fail "jq is required on PATH"
}

# A JSON string, including "". `jq -r` prints `null` and exits 0 when the key is
# missing, so the type is checked. (`jq -e` rejects `false` and `null`, not "".)
config_string() {
    require_jq
    jq -e "$2 | type == \"string\"" "$1" >/dev/null && jq -r "$2" "$1"
}

# A JSON number, printed without quotes.
config_number() {
    require_jq
    jq -e "$2 | type == \"number\"" "$1" >/dev/null && jq -r "$2" "$1"
}

# A JSON boolean, printed as `true` or `false`. `jq -e` on the value rejects `false`.
config_bool() {
    require_jq
    jq -e "$2 | type == \"boolean\"" "$1" >/dev/null && jq -r "$2" "$1"
}

# Length of a JSON array. `null | length` is 0, so a missing key must fail the type check.
config_length() {
    require_jq
    jq -e "$2 | type == \"array\"" "$1" >/dev/null && jq -r "$2 | length" "$1"
}

# One field of an object. `$3` is the key. Fail only when it is absent: a host runtime may be "".
config_key() {
    require_jq
    jq -e --arg key "$3" "$2 | has(\$key)" "$1" >/dev/null &&
        jq -r --arg key "$3" "$2 | .[\$key]" "$1"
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

# One line per host, separated by `|` (never in a plain name or path; unlike a tab, `read` keeps
# the empty field): label, data directory, runtime (empty: the saved one) and sync port. Fails
# when two hosts would sync on the same port.
resolve_hosts() {
    local count base root i label runtime variable sync_port seen=" "
    count=$(config_length "$DEV_CONFIG" '.hosts') || fail "config/dev.json has no hosts array"
    base=$(config_number "$DEV_CONFIG" '.base_port') || fail "config/dev.json has no base_port"
    port base_port "$base"
    root=$(config_string "$DEV_CONFIG" '.data_root') || fail "config/dev.json has no data_root"
    plain data_root "$root"
    for ((i = 0; i < count; i++)); do
        label=$(config_string "$DEV_CONFIG" ".hosts[$i].label") ||
            fail "host $i has no label in config/dev.json"
        [[ "$label" =~ ^[A-Za-z0-9_-]+$ ]] || fail "host label must be a single plain name, not '$label'"
        runtime=$(config_key "$DEV_CONFIG" ".hosts[$i]" runtime) ||
            fail "host $i has no runtime in config/dev.json"
        [ -z "$runtime" ] || plain "host $label runtime" "$runtime"
        variable="EVY_${label}_SYNC_PORT"
        if [ -n "${!variable-}" ]; then
            sync_port=${!variable}
            port "$variable" "$sync_port"
            sync_port=$((10#$sync_port))
        else
            sync_port=$((10#$base + i))
            port "base_port + $i" "$sync_port"
        fi
        [[ "$seen" != *" $sync_port "* ]] || fail "two hosts would both sync on port $sync_port"
        seen="$seen$sync_port "
        printf '%s|%s|%s|%s\n' "$label" "$root/$(printf '%s' "$label" | tr '[:upper:]' '[:lower:]')" \
            "$runtime" "$sync_port"
    done
}

# Fills `names`, `dirs`, `runtimes` and `ports` from `resolve_hosts`, one entry per host.
load_hosts() {
    local hosts label dir runtime sync_port
    hosts=$(resolve_hosts) || return 1
    names=() dirs=() runtimes=() ports=()
    while IFS='|' read -r label dir runtime sync_port; do
        names+=("$label") dirs+=("$dir") runtimes+=("$runtime") ports+=("$sync_port")
    done <<<"$hosts"
}

main() {
    set -euo pipefail
    cd "$EVY_ROOT"

    local package bin loopback relay host_count
    package=$(config_string "$DEV_CONFIG" '.package') || fail "config/dev.json has no package"
    plain package "$package"
    bin=$(config_string "$DEV_CONFIG" '.binary') || fail "config/dev.json has no binary"
    plain binary "$bin"
    loopback=$(config_string "$HOST_CONFIG" '.loopback') || fail "config/host.json has no loopback"
    [[ "$loopback" =~ ^[0-9.]+$|^[0-9a-fA-F:]+$ ]] || fail "loopback must be an IP address, not '$loopback'"
    local relay_flags=()
    relay=$(config_bool "$DEV_CONFIG" '.relay') || fail "config/dev.json relay must be a boolean"
    [ "$relay" = true ] || relay_flags=(--no-relay)
    host_count=$(config_length "$DEV_CONFIG" '.hosts') || fail "$DEV_CONFIG must list hosts"
    [ "$host_count" = 2 ] || fail "$DEV_CONFIG must describe exactly two hosts"
    local names dirs runtimes ports
    load_hosts || exit 1

    cargo build -p "$package"

    local ids=() i
    for i in 0 1; do
        ids+=("$("$bin" --data-dir "${dirs[$i]}" --print-id)")
        echo "host ${names[$i]}: ${ids[$i]} (${dirs[$i]}, sync $loopback:${ports[$i]})"
    done

    # Output is prefixed per host; `$!` is still the evy process (the prefixer runs in a
    # substitution).
    PIDS=()
    local other runtime_flags
    for i in 0 1; do
        other=$((1 - i))
        runtime_flags=()
        [ -z "${runtimes[$i]}" ] || runtime_flags=(--runtime "${runtimes[$i]}")
        "$bin" --name "${names[$i]}" --data-dir "${dirs[$i]}" \
            ${relay_flags[@]+"${relay_flags[@]}"} --sync-port "${ports[$i]}" \
            ${runtime_flags[@]+"${runtime_flags[@]}"} \
            --peer "${ids[$other]}" --peer-addr "${ids[$other]}=$loopback:${ports[$other]}" "$@" \
            > >(sed -u "s/^/[${names[$i]}] /") 2>&1 &
        PIDS+=($!)
    done

    trap stop INT TERM

    local status=0 pid rc
    for pid in "${PIDS[@]}"; do
        # `wait` returns early when a trapped signal arrives; keep waiting until the process is
        # gone, then collect its exit status (bash remembers it).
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
}

stop() {
    echo "stopping both hosts (graceful; this can take a few seconds)…"
    kill -TERM "${PIDS[@]}" 2>/dev/null || true
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
