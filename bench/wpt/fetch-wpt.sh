#!/bin/sh
# Fetches the WPT revision pinned in bench/wpt/wpt-revision.txt into DIR: one commit, no history, and only the paths
# bench/wpt/wpt-paths.txt lists (the test directories plus the support files they load). About 290 MB with its git directory, under a minute.
# Usage: bench/wpt/fetch-wpt.sh [--force] [--all] DIR   (WPT_REVISION=<sha> overrides the pin, WPT_REMOTE=<url> the repo)
# --all checks out the whole revision (every test directory: the full-suite run and coverage.mjs; about 1.1 GB).
# --venv also makes DIR/.git/pyro-venv, a Python venv with wptserve's requirements (run.mjs --server wptserve;
# WPT_PYTHON=<python 3.9+> picks the interpreter, default python3).
# DIR is new or empty, or a checkout this script made (it moves that one to the pinned revision in place; git refuses
# if local changes would be lost). A git checkout it did not make is used as it is when it is at the pinned
# revision, and refused otherwise; --force deletes DIR first.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
force=
all=
venv=
while :; do
  case "${1:-}" in
    --force) force=1; shift ;;
    --all) all=1; shift ;;
    --venv) venv=1; shift ;;
    *) break ;;
  esac
done
dir="${1:?usage: fetch-wpt.sh [--force] [--all] [--venv] DIR}"
rev="${WPT_REVISION:-$(tr -d '[:space:]' < "$here/wpt-revision.txt")}"
marker="$dir/.git/pyro-fetch-wpt"
# Sparse-checkout patterns, anchored at the WPT root; comments and blank lines dropped (a bare "/" would match all).
patterns() { grep -v -e '^#' -e '^[[:space:]]*$' "$here/wpt-paths.txt" | sed 's|^|/|'; }
head_of() { git -C "$dir" rev-parse HEAD 2>/dev/null || true; }
if [ -n "$force" ]; then rm -rf "$dir"; fi
if [ -e "$dir" ] && [ ! -f "$marker" ] && [ -n "$(ls -A "$dir")" ]; then
  if [ -d "$dir/.git" ] && [ "$(head_of)" = "$rev" ]; then
    echo "WPT $rev already in $dir (not made by fetch-wpt.sh: left as it is)"
    exit 0
  fi
  echo "fetch-wpt.sh: $dir exists and was not made by this script; give a new or empty directory, or --force to replace it" >&2
  exit 1
fi
if [ ! -f "$marker" ]; then
  git init -q "$dir"
  git -C "$dir" remote add origin "${WPT_REMOTE:-https://github.com/web-platform-tests/wpt.git}"
  echo "made by bench/wpt/fetch-wpt.sh" > "$marker"
fi
if [ -n "$all" ]; then
  git -C "$dir" sparse-checkout disable
else
  patterns | git -C "$dir" sparse-checkout set --no-cone --stdin
fi
make_venv() {
  [ -n "$venv" ] || return 0
  v="$dir/.git/pyro-venv"
  req="$dir/tools/serve/requirements.txt"
  # Kept when it was made from these requirements and still runs: a venv restored from a CI cache that another
  # machine saved points at that machine's interpreter, which may not be here.
  # tools/webtransport/requirements.txt (aioquic) is wptserve's WebTransport over HTTP/3 server.
  # pytest, pytest-asyncio and websockets run WPT's wdspec and aamtest suites.
  wtreq="$dir/tools/webtransport/requirements.txt"
  if [ -f "$v/.pyro-req" ] && cmp -s "$req" "$v/.pyro-req" && "$v/bin/python" -c 'import cryptography, aioquic, pytest, pytest_asyncio, websockets' 2>/dev/null; then return 0; fi
  rm -rf "$v"
  "${WPT_PYTHON:-python3}" -m venv "$v"
  "$v/bin/pip" install -q --disable-pip-version-check -r "$req"
  if [ -f "$wtreq" ]; then "$v/bin/pip" install -q --disable-pip-version-check -r "$wtreq"; fi
  "$v/bin/pip" install -q --disable-pip-version-check pytest pytest-asyncio websockets
  cp "$req" "$v/.pyro-req"
  echo "wptserve venv in $v ($("$v/bin/python" --version))"
}
if [ "$(head_of)" = "$rev" ]; then
  echo "WPT $rev already in $dir"
  make_venv
  exit 0
fi
# Blobless: the checkout then downloads only the files the sparse patterns select.
git -C "$dir" fetch -q --depth 1 --filter=blob:none origin "$rev"
git -C "$dir" -c advice.detachedHead=false checkout -q FETCH_HEAD
echo "WPT $rev in $dir ($(du -sh "$dir" | cut -f1))"
make_venv
