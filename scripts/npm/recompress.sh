#!/usr/bin/env bash
# Recompresses every .tgz of DIR with zopfli (a deflate encoder that writes the same gzip format, so
# npm and the registry see an ordinary .tgz), all of them in parallel. The same steps as the
# `package` job's loop. zopfli reads a named file only (stdin is not read: it prints "Please provide
# filename", writes an empty file and exits 0), so the tar goes through a file. A missing zopfli is a
# hard failure, never a fallback.
#
#   scripts/npm/recompress.sh DIR
set -euo pipefail
dir="${1:?usage: $0 DIR}"
command -v zopfli > /dev/null || { echo "::error::zopfli is not installed"; exit 1; }
recompress() {
  set -euo pipefail
  file="$1"
  gzip -dc "$file" > "$file.tar"
  zopfli --i5 -c "$file.tar" > "$file.z"
  test -s "$file.z"
  gzip -t "$file.z"
  cmp "$file.tar" <(gzip -dc "$file.z")
  mv "$file.z" "$file"
  rm "$file.tar"
  tar -tzf "$file" > /dev/null
}
export -f recompress
printf '%s\0' "$dir"/*.tgz | xargs -0 -n1 -P"${RECOMPRESS_JOBS:-5}" bash -c 'recompress "$0"'
