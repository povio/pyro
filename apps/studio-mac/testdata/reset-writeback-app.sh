#!/bin/sh
# Puts the write-back fixture's sources back to their pristine state (keeps node_modules).
# Usage: reset-writeback-app.sh [/tmp/pyro-wt-app]   (first time: bun install in that folder)
set -eu
DEST=${1:-/tmp/pyro-wt-app}
mkdir -p "$DEST"
rm -rf "$DEST/.pyro-studio"
rsync -a "$(cd "$(dirname "$0")" && pwd)/writeback-app/" "$DEST/"
[ -d "$DEST/node_modules" ] || (cd "$DEST" && bun install)
