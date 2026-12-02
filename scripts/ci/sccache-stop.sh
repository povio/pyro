#!/usr/bin/env bash
# Print sccache stats and shut down this job's isolated sccache daemon without
# ever hanging if the daemon wedged, then clean up its socket directory.
set -euo pipefail

run_bounded() {
  local secs="$1"
  shift
  "$@" &
  local pid=$!
  ( sleep "$secs" && kill "$pid" 2>/dev/null || true ) &
  local killer=$!
  wait "$pid" 2>/dev/null || true
  kill "$killer" 2>/dev/null || true
  wait "$killer" 2>/dev/null || true
}

run_bounded 5 sccache --show-stats || true
run_bounded 5 sccache --stop-server || true

if [ -n "${SCCACHE_SERVER_UDS:-}" ]; then
  if [ -x /usr/sbin/lsof ] && [ -S "$SCCACHE_SERVER_UDS" ]; then
    pids="$(/usr/sbin/lsof -t "$SCCACHE_SERVER_UDS" 2>/dev/null || true)"
    if [ -n "$pids" ]; then
      # shellcheck disable=SC2086
      kill -9 $pids 2>/dev/null || true
    fi
  fi
  rm -rf "$(dirname "$SCCACHE_SERVER_UDS")"
fi
