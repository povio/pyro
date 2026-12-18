#!/bin/sh
# Copies the structure fixture to DEST and gives it node_modules: NODE_MODULES_FROM (linked) or, by default, a clone of
# <dest>/../wt-app/node_modules (what reset-writeback-app.sh made).
# Usage: reset-structure-app.sh <dest>
set -eu
[ $# -ge 1 ] || { echo "usage: $0 <dest>" >&2; exit 2; }
DEST=$1
rm -rf "$DEST/src"
mkdir -p "$DEST"
rsync -a --exclude node_modules "$(cd "$(dirname "$0")" && pwd)/structure-app/" "$DEST/"
FROM=${NODE_MODULES_FROM:-$(dirname "$DEST")/wt-app/node_modules}
[ -e "$DEST/node_modules" ] || ln -s "$FROM" "$DEST/node_modules"
