#!/bin/sh
# Installs Ollama as a system service with the settings EVY needs. It runs as root, and EVY hands its
# text itself to the shell: a file of the owner's could be exchanged while the password prompt is open.
# EVY cannot end what runs as root, so every limit is enforced in here.
#
#   sh -c <this text> evy-install-ollama <address of the official installer> <settings folder of the
#   service> <lock file> <seconds for all of it> <seconds from asking a command to end to killing it>
#   <largest installer in bytes> <seconds for its download> <version> <NAME=value>...
#
# An empty version is the latest. With an empty settings folder the service keeps the settings it has.
set -eu
# A command that asks something would wait until its limit.
exec </dev/null

installer=$1 settings=$2 lock=$3 limit=$4 grace=$5 max_bytes=$6 max_download=$7 version=$8
shift 8

work=
# pkexec says with 126 and 127 that this never ran, so whatever fails in here ends with 1.
finish() {
    status=$?
    [ -z "$work" ] || rm -rf "$work"
    [ "$status" -eq 0 ] || exit 1
}
trap finish EXIT

for needed in timeout flock curl; do
    if ! command -v "$needed" >/dev/null; then
        echo "$needed is missing, and nothing can be installed safely without it" >&2
        exit 1
    fi
done

end=$(($(date +%s) + limit))
# Runs a command in what is left of the time for all of them.
within() {
    left=$((end - $(date +%s)))
    if [ "$left" -le 0 ]; then
        echo "it took longer than $limit seconds" >&2
        return 1
    fi
    timeout -k "$grace" "$left" "$@"
}

# What it starts inherits the lock, so it is free only once nothing of an install runs any more.
exec 9>"$lock"
if ! flock -n 9; then
    echo "another installation of Ollama is still running" >&2
    exit 1
fi
work=$(mktemp -d)

# The official installer unpacks with it and does not install it.
if ! command -v zstd >/dev/null; then
    if command -v apt-get >/dev/null; then
        within apt-get update
        within apt-get install -y zstd
    elif command -v dnf >/dev/null; then
        within dnf install -y zstd
    elif command -v pacman >/dev/null; then
        within pacman -S --noconfirm zstd
    elif command -v zypper >/dev/null; then
        within zypper --non-interactive install zstd
    else
        echo "zstd is missing, and no known package manager can install it" >&2
        exit 1
    fi
fi

# First, so that the service has its settings from its first start, and also when the installer fails
# after it: the graphics drivers it installs last are optional.
umask 022
if [ -n "$settings" ]; then
    mkdir -p "$settings"
    {
        echo '[Service]'
        for variable; do
            printf 'Environment="%s"\n' "$variable"
        done
    } >"$settings/evy.conf"
fi

# curl knows the size of some downloads only as they arrive, so the largest file is limited too.
(
    ulimit -f $((max_bytes / 512 + 1))
    within curl --proto '=https' --proto-redir '=https' --max-filesize "$max_bytes" \
        --max-time "$max_download" --fail --silent --show-error --location \
        --output "$work/install.sh" "$installer"
)
# The installer uses the first of its folders that is on PATH, and pkexec leaves /usr/local/bin out.
(
    PATH=$PATH:/usr/local/bin
    [ -z "$version" ] || export OLLAMA_VERSION="$version"
    within sh "$work/install.sh"
)

if command -v systemctl >/dev/null; then
    within systemctl daemon-reload
    within systemctl restart ollama
fi
