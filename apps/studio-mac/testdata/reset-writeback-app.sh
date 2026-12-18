#!/bin/sh
# Puts the write-back fixture's sources into DEST in their pristine state (keeps node_modules).
# Usage: reset-writeback-app.sh <dest>   (first time in a folder: bun install, or NODE_MODULES_CLONE_FROM=<a node_modules> to
# clone one copy-on-write instead; run-tests.sh does that so every run has its own folder)
set -eu
[ $# -ge 1 ] || { echo "usage: $0 <dest>" >&2; exit 2; }
DEST=$1
mkdir -p "$DEST"
rm -rf "$DEST/.pyro-studio"
rsync -a "$(cd "$(dirname "$0")" && pwd)/writeback-app/" "$DEST/"
if [ ! -d "$DEST/node_modules" ]; then
  if [ -n "${NODE_MODULES_CLONE_FROM:-}" ]; then cp -cR "$NODE_MODULES_CLONE_FROM" "$DEST/node_modules"; else (cd "$DEST" && bun install); fi
fi
