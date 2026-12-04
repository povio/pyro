#!/usr/bin/env bash
set -euo pipefail

# Runner-agnostic 20 GB LRU local disk cache for CI artifacts (patched-jsc, browser.tgz).
# Usage:
#   bench/wpt/local-cache.sh restore <kind> <key> <dest>
#   bench/wpt/local-cache.sh save    <kind> <key> <src>

cmd="${1:?usage: local-cache.sh <restore|save> <kind> <key> <path>}"
kind="${2:?missing kind}"
key="${3:?missing key}"
target="${4:?missing path}"

if [ -n "${PYRO_CI_CACHE_DIR:-}" ]; then
  root="$PYRO_CI_CACHE_DIR"
elif [ "$(uname -s)" = "Darwin" ]; then
  root="$HOME/Library/Caches/pyro-ci"
else
  root="$HOME/.cache/pyro-ci"
fi

max_gb="${PYRO_CI_CACHE_MAX_GB:-20}"
max_kb=$((max_gb * 1024 * 1024))
entry="$root/$kind/$key"

prune_cache() {
  [ -d "$root" ] || return 0
  local total_kb
  total_kb=$(du -sk "$root" 2>/dev/null | awk '{print $1}')
  [ -n "$total_kb" ] || return 0
  while [ "$total_kb" -gt "$max_kb" ]; do
    # Find oldest non-temp entry by mtime across all kinds.
    local oldest=""
    oldest=$(find "$root" -mindepth 2 -maxdepth 2 ! -name '.tmp.*' -print0 2>/dev/null | while IFS= read -r -d '' p; do
      if [ "$(uname -s)" = "Darwin" ]; then
        printf '%s\t%s\n' "$(stat -f '%m' "$p")" "$p"
      else
        printf '%s\t%s\n' "$(stat -c '%Y' "$p")" "$p"
      fi
    done | sort -n | head -n 1 | cut -f2-)
    [ -n "$oldest" ] || break
    [ "$oldest" = "$entry" ] && break
    echo "local-cache PRUNE: $oldest (total ${total_kb}KB > ${max_kb}KB)"
    rm -rf "$oldest"
    total_kb=$(du -sk "$root" 2>/dev/null | awk '{print $1}')
    [ -n "$total_kb" ] || break
  done
}

case "$cmd" in
  restore)
    if [ -e "$entry" ]; then
      touch "$entry" 2>/dev/null || true
      mkdir -p "$(dirname "$target")"
      if [ -d "$entry" ]; then
        rm -rf "$target"
        cp -a "$entry" "$target"
      else
        rm -f "$target"
        ln -f "$entry" "$target" 2>/dev/null || cp -p "$entry" "$target"
      fi
      echo "local-cache HIT: $kind/$key -> $target"
      exit 0
    fi
    echo "local-cache MISS: $kind/$key"
    exit 1
    ;;
  save)
    [ -e "$target" ] || { echo "local-cache SAVE skipped (missing $target)"; exit 0; }
    mkdir -p "$root/$kind"
    tmp="$root/$kind/.tmp.${key}.$$"
    rm -rf "$tmp"
    if [ -d "$target" ]; then
      cp -a "$target" "$tmp"
    else
      cp -p "$target" "$tmp"
    fi
    rm -rf "$entry"
    mv "$tmp" "$entry"
    touch "$entry" 2>/dev/null || true
    echo "local-cache SAVED: $kind/$key"
    prune_cache
    ;;
  *)
    echo "unknown command: $cmd" >&2
    exit 2
    ;;
esac
