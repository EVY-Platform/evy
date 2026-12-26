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
# Callers must `|| fail` outside the substitution: `resolve_hosts` runs inside `$(…)`, where bash
# turns `set -e` off, so a failing assignment would go unnoticed.
require_jq() {
    command -v jq >/dev/null || fail "jq is required on PATH"
}

# One JSON value. TYPE is string, number, boolean or array (an array yields its length).
# A missing key is null and fails the type check. "" is a string, so an empty runtime is kept.
# `error` fails the command without `-e`, which would also reject a legitimate `false`.
config() {
    local file=$1 path=$2 type=$3
    jq -r --arg t "$type" \
        "$path | if type != \$t then error(\"expected \" + \$t) elif \$t == \"array\" then length else . end" \
        "$file"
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
    # Either test failing is a bad port, so `A && B || fail` is the intent.
    # shellcheck disable=SC2015
    [[ "$2" =~ ^[0-9]+$ ]] && ((10#$2 >= 1 && 10#$2 <= 65535)) ||
        fail "$1 must be a port number from 1 to 65535, not '$2'"
}

# One line per host, separated by `|` (never in a plain name or path; unlike a tab, `read` keeps
# the empty field): label, data directory, runtime (empty: the saved one) and sync port. Fails
# when two hosts would sync on the same port.
resolve_hosts() {
    # `main` also checks, but tests source this file and call `load_hosts` directly.
    require_jq
    local count base root i label runtime variable sync_port seen=" "
    count=$(config "$DEV_CONFIG" '.hosts' array) || fail "config/dev.json has no hosts array"
    base=$(config "$DEV_CONFIG" '.base_port' number) || fail "config/dev.json has no base_port"
    port base_port "$base"
    root=$(config "$DEV_CONFIG" '.data_root' string) || fail "config/dev.json has no data_root"
    plain data_root "$root"
    for ((i = 0; i < count; i++)); do
        label=$(config "$DEV_CONFIG" ".hosts[$i].label" string) ||
            fail "host $i has no label in config/dev.json"
        [[ "$label" =~ ^[A-Za-z0-9_-]+$ ]] || fail "host label must be a single plain name, not '$label'"
        runtime=$(config "$DEV_CONFIG" ".hosts[$i].runtime" string) ||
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
    require_jq

    local package bin loopback relay
    package=$(config "$DEV_CONFIG" '.package' string) || fail "config/dev.json has no package"
    plain package "$package"
    bin=$(config "$DEV_CONFIG" '.binary' string) || fail "config/dev.json has no binary"
    plain binary "$bin"
    loopback=$(config "$HOST_CONFIG" '.loopback' string) || fail "config/host.json has no loopback"
    [[ "$loopback" =~ ^[0-9.]+$|^[0-9a-fA-F:]+$ ]] || fail "loopback must be an IP address, not '$loopback'"
    local relay_flags=()
    relay=$(config "$DEV_CONFIG" '.relay' boolean) || fail "config/dev.json relay must be a boolean"
    [ "$relay" = true ] || relay_flags=(--no-relay)
    local names dirs runtimes ports
    load_hosts || exit 1
    [ "${#names[@]}" -eq 2 ] || fail "$DEV_CONFIG must describe exactly two hosts"

    # The host's own package has the program that EVY starts beside itself.
    cargo build -p "$package" -p evy-host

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
