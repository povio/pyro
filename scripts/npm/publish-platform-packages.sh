#!/usr/bin/env bash
# Publishes the packed @povio/pyro-<platform>-<arch> tarballs of DIR (one `npm publish` each).
#
#   scripts/npm/publish-platform-packages.sh DIR optional|strict
#
# Environment: VERSION and DIST_TAG (required); NPM_PUBLISH_SLEEP (seconds between attempts,
# default 30, multiplied by the attempt number).
#
# optional  The additive stage-1 job. A package that does not exist on the registry yet, or whose
#           trusted-publisher binding does not exist (npm answers 404 or 403 to the publish, or has no
#           credentials for it), is SKIPPED with a ::warning::, never an error, and never created by
#           accident; a version already on the registry is skipped too. An unrecognised failure
#           is retried once, then also a warning and a skip: this mode never exits 1 for a package.
# strict    The platform layout, where a thin @povio/pyro that pins these packages is published
#           afterwards: every package must end up on the registry at VERSION, or this exits 1.
#
# Each package is handled on its own: one skipped or failed does not stop the others.
set -uo pipefail

dir="${1:?usage: $0 DIR optional|strict}"
mode="${2:?usage: $0 DIR optional|strict}"
: "${VERSION:?VERSION is required}" "${DIST_TAG:?DIST_TAG is required}"
[[ "$mode" == optional || "$mode" == strict ]] || { echo "::error::mode must be optional or strict, not $mode"; exit 2; }
sleep_unit="${NPM_PUBLISH_SLEEP:-30}"
# strict: four attempts, then an error. optional: one retry, then a warning and a skip (never a failed job).
attempts=4
[[ "$mode" == optional ]] && attempts=2

shopt -s nullglob
tarballs=("$dir"/povio-pyro-{darwin-arm64,darwin-x64,linux-arm64,linux-x64}-*.tgz)
if [[ ${#tarballs[@]} -eq 0 ]]; then
  echo "::$([[ $mode == strict ]] && echo error || echo warning)::no platform package tarballs in $dir"
  [[ $mode == optional ]]
  exit $?
fi

published=() skipped=() failed=()
# A skipped package in strict mode is an error: the thin package needs it.
skip() {
  local name="$1" why="$2"
  if [[ "$mode" == strict ]]; then
    echo "::error::$name@$VERSION is not on the registry: $why"
    failed+=("$name")
  else
    echo "::warning::$name@$VERSION not published (skipped): $why"
    skipped+=("$name: $why")
  fi
}

# "Not there": the package does not exist (E404), or the registry refused this publisher (E403/E401,
# or no credentials: the trusted publisher is not bound to the package).
missing_or_refused() { grep -Eq 'E404|E403|E401|404 Not Found|403 Forbidden|401 Unauthorized|ENEEDAUTH|Unable to authenticate|Not found' <<< "$1"; }

for tarball in "${tarballs[@]}"; do
  name="$(tar -xOzf "$tarball" package/package.json | node -p 'JSON.parse(require("fs").readFileSync(0, "utf8")).name')"
  on_registry() { [[ "$(npm view "$name@$VERSION" version 2>/dev/null)" == "$VERSION" ]]; }

  if on_registry; then
    echo "$name@$VERSION is on the registry"
    skipped+=("$name: already on the registry")
    continue
  fi
  # The package itself must exist, or the publish would try to create it (and, without a
  # trusted publisher, fail). A transient registry error is not "does not exist": only a 404 is.
  lookup="$(npm view "$name" name 2>&1)"
  if [[ $? -ne 0 ]] && missing_or_refused "$lookup"; then
    skip "$name" "the package does not exist on npmjs.com yet (create the name and its trusted publisher, see docs/NPM_PUBLISHING.md)"
    continue
  fi

  done_one=false
  for attempt in $(seq 1 "$attempts"); do
    if on_registry; then done_one=true; published+=("$name (already there)"); break; fi
    out="$(npm publish "./$tarball" --access public --tag "$DIST_TAG" 2>&1)"
    status=$?
    printf '%s\n' "$out"
    if [[ $status -eq 0 ]]; then done_one=true; published+=("$name"); break; fi
    # An attempt whose reply was lost, or a version published meanwhile.
    if on_registry; then done_one=true; published+=("$name (already there)"); break; fi
    if missing_or_refused "$out"; then
      skip "$name" "npm refused the publish (404/403 or no credentials): the trusted publisher of $name for this workflow is probably not configured. npm said: $(grep -E 'npm (error|ERR!)' <<< "$out" | head -3 | tr '\n' ' ')"
      done_one=skipped
      break
    fi
    echo "::warning::npm publish of $name attempt $attempt failed"
    sleep $((attempt * sleep_unit))
  done
  if [[ "$done_one" == false ]]; then
    if [[ "$mode" == optional ]]; then
      skip "$name" "npm failed $attempts times in a row with an error that is not a missing package or a refused publisher; the next release publishes it"
    else
      echo "::error::$name@$VERSION was not published"
      failed+=("$name")
    fi
  fi
done

{
  echo "### Platform packages (@povio/pyro-*) $VERSION ($mode)"
  for item in ${published[@]+"${published[@]}"}; do echo "- published: $item"; done
  for item in ${skipped[@]+"${skipped[@]}"}; do echo "- skipped: $item"; done
  for item in ${failed[@]+"${failed[@]}"}; do echo "- FAILED: $item"; done
} | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
[[ ${#failed[@]} -eq 0 ]]
