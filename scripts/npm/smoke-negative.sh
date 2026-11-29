#!/usr/bin/env bash
# The negative case of the platform layout: the thin @povio/pyro alone (--omit=optional) must fail
# with the error that names this machine's platform package, never launch some other browser.
#
#   scripts/npm/smoke-negative.sh TARBALL_DIR
#
# TARBALL_DIR holds povio-pyro-VERSION.tgz (the thin package).
set -euo pipefail
tarballs="$(cd "${1:?usage: $0 TARBALL_DIR}" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
export npm_config_cache="${npm_config_cache:-$tmp/npm-cache}"
node_id="$(node -p 'process.platform + "-" + process.arch')"
shopt -s nullglob
thin=("$tarballs"/povio-pyro-[0-9]*.tgz)
[[ ${#thin[@]} -eq 1 ]] || { echo "::error::expected one thin tarball in $tarballs"; exit 1; }
mkdir "$tmp/bare" && cd "$tmp/bare"
npm init -y > /dev/null
npm install --ignore-scripts --omit=optional --no-audit --no-fund "${thin[0]}"
[[ ! -e node_modules/@povio/pyro-$node_id ]] || { echo "::error::an optional dependency was installed despite --omit=optional"; exit 1; }
if ./node_modules/.bin/pyro version > "$tmp/neg.out" 2>&1; then echo "::error::the thin package alone launched a browser"; exit 1; fi
grep -F "@povio/pyro-$node_id" "$tmp/neg.out" | grep -qF "is not installed"
grep -qF "optional dependency" "$tmp/neg.out"
grep -qF -- "--omit=optional" "$tmp/neg.out"
echo "smoke-negative ok ($node_id)"
