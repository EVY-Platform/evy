#!/bin/sh
# Installs Ollama as a system service that serves the context size EVY needs. EVY copies this file to
# its data folder and runs it there as root, through pkexec, whose password prompt shows its name.
#
#   evy-install-ollama <address of the official installer> <settings folder of the service> <NAME=value>
set -eu

installer=$1
settings=$2
context=$3

work=$(mktemp -d)
# pkexec says with 126 and 127 that this never ran, so whatever fails in here ends with 1.
finish() {
    status=$?
    rm -rf "$work"
    [ "$status" -eq 0 ] || exit 1
}
trap finish EXIT

# The official installer unpacks with it and does not install it.
if ! command -v zstd >/dev/null; then
    if command -v apt-get >/dev/null; then
        apt-get update
        apt-get install -y zstd
    elif command -v dnf >/dev/null; then
        dnf install -y zstd
    elif command -v pacman >/dev/null; then
        pacman -S --noconfirm zstd
    elif command -v zypper >/dev/null; then
        zypper --non-interactive install zstd
    else
        echo "zstd is missing, and no known package manager can install it" >&2
        exit 1
    fi
fi

# First, so that the service has the context size from its first start, and also when the installer
# fails after it: the graphics drivers it installs last are optional.
umask 022
mkdir -p "$settings"
printf '[Service]\nEnvironment="%s"\n' "$context" >"$settings/evy.conf"

curl --fail --silent --show-error --location --output "$work/install.sh" "$installer"
# The installer uses the first of its folders that is on PATH, and pkexec leaves /usr/local/bin out.
PATH="$PATH:/usr/local/bin" sh "$work/install.sh"

if command -v systemctl >/dev/null; then
    systemctl daemon-reload
    systemctl restart ollama
fi
