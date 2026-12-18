#!/bin/bash
# Builds once, prepares every fixture in a fresh temp folder, runs all 17 scripted modes and prints a table.
# Usage: run-tests.sh [--no-build] [--keep] [mode ...]      e.g.  run-tests.sh --selftest --edittest
#   env: BIN=<binary> (skip the build and run this one, e.g. the one inside the .app)  TIMEOUT=<seconds per mode, default 300>
#        PROFILE=<cargo profile>  KEEP=1 (keep the run folder)
# Every run uses its own folder (mktemp), its own pictures folder ($STUDIO_SHOTS) and a free port for the prototype dev
# server, so two runs at the same time cannot collide. Never calls the real Boards/Robodev services or the claude/codex CLIs
# (the modes use fakes). Exit status is non-zero when any mode fails.
set -u
cd "$(dirname "$0")"
HERE=$(pwd)
ROOT=$(cd ../.. && pwd)
PROFILE=${PROFILE:-test-fast}
TIMEOUT=${TIMEOUT:-300}
export PATH="$HOME/.cargo/bin:$PATH"
# Tests never read the saved Boards sign-in (the boards test brings its own fake server and token).
export PYRO_STUDIO_NO_BOARDS=1

BUILD=1; KEEP=${KEEP:-0}; MODES=()
for a in "$@"; do
  case "$a" in
    --no-build) BUILD=0 ;;
    --keep) KEEP=1 ;;
    --*) MODES+=("${a#--}") ;;
    *) MODES+=("$a") ;;
  esac
done
ALL=(selftest inspecttest edittest shelltest writetest assistanttest statestest structuretest flowstest inputtest boardstest localbuildtest threadstest e2etest demotest backendtest tourtest)
[ ${#MODES[@]} -gt 0 ] || MODES=("${ALL[@]}")

if [ -z "${BIN:-}" ]; then
  if [ "$BUILD" = 1 ]; then ./build.sh >"${TMPDIR:-/tmp}/studio-build.$$.log" 2>&1 || { tail -30 "${TMPDIR:-/tmp}/studio-build.$$.log"; echo "build failed"; exit 2; }; fi
  OUT="$ROOT/target/$PROFILE"
  BIN=$(PYRO_STUDIO_LIB="$OUT" swift build -c release --show-bin-path 2>/dev/null)/StudioMac
fi
[ -x "$BIN" ] || { echo "no binary at $BIN"; exit 2; }
BINDIR=$(dirname "$BIN")
# The fake-provider modes find the helper binaries next to the build output unless the bundle already set them.
export PYRO_STUDIO_MCP=${PYRO_STUDIO_MCP:-$ROOT/target/$PROFILE/studio-mcp}

RUN=$(mktemp -d "${TMPDIR:-/tmp}/studio-run.XXXXXX")
export STUDIO_SHOTS="$RUN/shots"; mkdir -p "$STUDIO_SHOTS" "$RUN/logs"
DEV_PID=""
cleanup() {
  [ -n "$DEV_PID" ] && { pkill -P "$DEV_PID" 2>/dev/null; kill "$DEV_PID" 2>/dev/null; [ -n "${DEV_PORT:-}" ] && lsof -ti "tcp:$DEV_PORT" -sTCP:LISTEN 2>/dev/null | xargs kill 2>/dev/null; }
  if [ "$KEEP" = 1 ]; then echo "run folder kept: $RUN"; else rm -rf "$RUN"; fi
}
trap cleanup EXIT

free_port() { python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])'; }
port_taken() { lsof -ti "tcp:$1" -sTCP:LISTEN >/dev/null 2>&1; }

# No test may capture the real screen (it caught the user's other windows): renders go through renderOffscreen.
if grep -rnE 'screencapture|CGWindowListCreateImage|CGDisplayCreateImage|SCScreenshotManager|ScreenCaptureKit' "$HERE/Sources" "$HERE"/*.sh --include='*.swift' --include='*.sh' | grep -v 'run-tests.sh' ; then echo "FAIL: screen capture API in the sources (use renderOffscreen)"; exit 2; fi

want() { local m; for m in "${MODES[@]}"; do [ "$m" = "$1" ] && return 0; done; return 1; }

# A fresh git repository with a bare origin: $1 = folder (made here), the repo is $1/repo.
mkrepo() {
  mkdir -p "$1" && git init -q --bare -b main "$1/origin.git" && git clone -q "$1/origin.git" "$1/repo" 2>/dev/null
  ( cd "$1/repo" && printf '<!doctype html><title>Fixture</title><h1 id="title">Hello</h1><p>body</p>\n' > index.html && printf '{"name":"fixture"}\n' > package.json &&
    git add . && git -c user.name=T -c user.email=t@t -c commit.gpgsign=false commit -q -m init && git push -q -u origin main )
}

NEED_DEV=0; { want selftest || want inspecttest || want edittest; } && NEED_DEV=1
if [ "$NEED_DEV" = 1 ]; then
  DEV_PORT=5301; port_taken 5301 && DEV_PORT=$(free_port)
  ( cd "$ROOT/apps/studio" && exec bunx --bun vite --port "$DEV_PORT" --strictPort --host 127.0.0.1 >"$RUN/logs/devserver.log" 2>&1 ) &
  DEV_PID=$!
  for _ in $(seq 1 100); do curl -sf "http://127.0.0.1:$DEV_PORT/" >/dev/null 2>&1 && break; sleep 0.3; done
  curl -sf "http://127.0.0.1:$DEV_PORT/" >/dev/null 2>&1 || { echo "prototype dev server did not start on $DEV_PORT"; tail -5 "$RUN/logs/devserver.log"; exit 2; }
  DEV_URL="http://127.0.0.1:$DEV_PORT/"
fi

# Fixtures that need node_modules: one install in a cache, cloned copy-on-write into each run.
CACHE="$HOME/.cache/pyro-studio-tests/writeback-node-modules"
if want writetest || want structuretest; then
  if [ ! -d "$CACHE/node_modules" ]; then sh testdata/reset-writeback-app.sh "$CACHE" >/dev/null 2>&1 || { echo "bun install of the fixture failed"; exit 2; }; fi
  NODE_MODULES_CLONE_FROM="$CACHE/node_modules" sh testdata/reset-writeback-app.sh "$RUN/wt-app" >/dev/null || exit 2
  sh testdata/reset-structure-app.sh "$RUN/st-app" >/dev/null || exit 2
fi

args_for() {
  case "$1" in
    selftest|inspecttest|edittest) echo "--$1 $DEV_URL" ;;
    shelltest) mkrepo "$RUN/shell" && echo "--shelltest $RUN/shell/repo --data-dir $RUN/shell/data --screenshot $STUDIO_SHOTS/shell" ;;
    assistanttest) mkrepo "$RUN/assistant" && echo "--assistanttest $RUN/assistant/repo --data-dir $RUN/assistant/data --screenshot $STUDIO_SHOTS/assistant" ;;
    writetest) echo "--writetest $RUN/wt-app" ;;
    structuretest) echo "--structuretest $RUN/st-app" ;;
    statestest) echo "--statestest $RUN/states" ;;
    flowstest) echo "--flowstest $RUN/flows" ;;
    inputtest) echo "--inputtest $RUN/input" ;;
    e2etest) echo "--e2etest $RUN/e2e" ;;
    demotest) echo "--demotest $RUN/demo" ;;
    localbuildtest) mkrepo "$RUN/localbuild" && echo "--localbuildtest $RUN/localbuild/repo --data-dir $RUN/localbuild/data --screenshot $STUDIO_SHOTS/localbuild" ;;
    threadstest) mkrepo "$RUN/threads" && echo "--threadstest $RUN/threads/repo --data-dir $RUN/threads/data --screenshot $STUDIO_SHOTS/threads" ;;
    boardstest) echo "--boardstest $RUN/boards --screenshot $STUDIO_SHOTS/boards" ;;
    tourtest) mkrepo "$RUN/tour" && echo "--tourtest $RUN/tour/repo --data-dir $RUN/tour/data --screenshot $STUDIO_SHOTS/tour" ;;
    backendtest) echo "--backendtest $RUN/backend --screenshot $STUDIO_SHOTS/backend" ;;
  esac
}

run_with_timeout() {
  local secs=$1; shift
  perl -e 'alarm shift; exec @ARGV' "$secs" "$@"
}

rm -rf "$HERE/.last-failures"
ROWS=(); FAILS=0
for m in "${MODES[@]}"; do
  A=$(args_for "$m")
  [ -n "$A" ] || { echo "unknown mode $m"; FAILS=$((FAILS + 1)); continue; }
  LOG="$RUN/logs/$m.log"
  T0=$(perl -MTime::HiRes=time -e 'print time')
  # shellcheck disable=SC2086
  run_with_timeout "$TIMEOUT" "$BIN" $A >"$LOG" 2>&1 </dev/null
  RC=$?
  T1=$(perl -MTime::HiRes=time -e 'print time')
  SECS=$(perl -e "printf '%.0f', $T1 - $T0")
  # The scripted modes print their own FAIL lines; an exit status of 0 with one of them is still a failure.
  BAD=$(grep -cE '(^|test: |: )FAIL|^FAIL ' "$LOG")
  if [ "$RC" = 0 ] && [ "$BAD" = 0 ]; then R=PASS; else R=FAIL; FAILS=$((FAILS + 1)); fi
  NOTE=""
  [ "$RC" = 142 ] && NOTE="timed out after ${TIMEOUT}s"
  [ "$R" = FAIL ] && NOTE="${NOTE:+$NOTE; }exit $RC, $BAD FAIL lines"
  case "$m" in
    selftest) NOTE="$NOTE$(grep -m1 'selftest: style edit' "$LOG" | sed 's/.*main thread: //')" ;;
    edittest) NOTE="$NOTE$(grep -m3 -E 'edittest:.*p50' "$LOG" | sed 's/edittest: //' | tr '\n' ' ')" ;;
  esac
  ROWS+=("$(printf '%-14s %-5s %5ss  %s' "$m" "$R" "$SECS" "$NOTE")")
  if [ "$R" = FAIL ]; then mkdir -p "$HERE/.last-failures"; cp "$LOG" "$HERE/.last-failures/$m.log"; fi
  pkill -f "$RUN" 2>/dev/null   # stray children of the mode (dev servers, fake servers) that outlived the app
done

echo
echo "load: $(uptime | sed 's/.*load averages*: //')    run folder: $RUN    pictures: $STUDIO_SHOTS"
printf '%-14s %-5s %6s  %s\n' MODE RESULT TIME DETAIL
printf '%s\n' "${ROWS[@]}"
if [ "$KEEP" != 1 ] && [ "$FAILS" != 0 ]; then echo "failing logs copied to $HERE/.last-failures/"; fi
[ "$FAILS" = 0 ] && echo "ALL ${#MODES[@]} MODES PASSED" || echo "$FAILS FAILED"
[ "$FAILS" = 0 ]
