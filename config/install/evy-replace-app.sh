#!/bin/sh
# Puts a copy of an app in the place of the one that is there, which goes back if the copy fails. It may
# run as root, so EVY hands its text itself to the shell.
#
#   sh -c <this text> evy-replace-app <new app> <its place>
set -eu
new=$1 place=$2
old=$place.evy-old

rm -rf "$old"
[ ! -e "$place" ] || mv "$place" "$old"
if ! cp -Rp "$new" "$place"; then
    rm -rf "$place"
    [ ! -e "$old" ] || mv "$old" "$place"
    exit 1
fi
rm -rf "$old"
