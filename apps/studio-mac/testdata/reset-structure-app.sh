#!/bin/sh
# Copies the structure fixture to DEST (default /tmp/pyro-st-app) and links node_modules from the write-back fixture's copy.
# Usage: reset-structure-app.sh [dest]   (run reset-writeback-app.sh once first, it installs the dependencies)
set -eu
DEST=${1:-/tmp/pyro-st-app}
rm -rf "$DEST/src"
mkdir -p "$DEST"
rsync -a --exclude node_modules "$(cd "$(dirname "$0")" && pwd)/structure-app/" "$DEST/"
[ -e "$DEST/node_modules" ] || ln -s "${NODE_MODULES_FROM:-/tmp/pyro-wt-app/node_modules}" "$DEST/node_modules"
