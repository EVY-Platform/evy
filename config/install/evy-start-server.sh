#!/bin/bash
# WORKAROUND(docs/upstream/ollama-app-asks-for-a-password.md): Ollama's app asks before its server runs.
# This starts a server from its program and leaves it running after EVY ends. It leads a process group of its
# own, as a server that EVY starts itself does: that is how EVY finds the servers to end. It is for bash, as
# not every sh gives a process its own group without a terminal.
#
#   bash -c <this text> evy-start-server <program> <log> <NAME=value> <arguments...>
set -eu
program=$1 log=$2 address=$3
shift 3

mkdir -p "$(dirname "$log")"
set -m
env "$address" "$program" "$@" </dev/null >>"$log" 2>&1 &
