#!/usr/bin/env bash
# vendor/libvpx: the VP8/VP9 decoder (BSD-3-Clause + the WebM patent grant), vendored from an exact upstream tag
# and checked against its commit hash. Nothing in the vendored tree is edited: files and directories the decoder
# library does not use are left out (the list is PRUNE below, nothing else differs from `git archive <tag>`).
#
#   scripts/vendor/libvpx.sh fetch [TAG COMMIT]   Replaces vendor/libvpx from upstream (default: the pin in vendor/libvpx/PIN).
#                                                 To move to a new release: pass its tag and the commit the tag points at,
#                                                 then update vendor/libvpx/README.pyro.md and PIN.
#   scripts/vendor/libvpx.sh check                Rebuilds the pruned upstream in a temporary directory and fails on any
#                                                 difference from vendor/libvpx (README.pyro.md and PIN are ours).
#   scripts/vendor/libvpx.sh latest               Compares the pin with upstream's newest release tag (git ls-remote);
#                                                 exit 1 when upstream has a newer one. The advisory watch: cargo-deny
#                                                 cannot see vendored C, run this (or have a scheduled job run it).
#
# Upstream: https://chromium.googlesource.com/webm/libvpx (the project's canonical repository).
set -euo pipefail
cd "$(dirname "$0")/../.."
UPSTREAM=https://chromium.googlesource.com/webm/libvpx
DEST=vendor/libvpx
# Left out of the vendored tree: unit tests and their data, third-party code only tests and tools use (googletest,
# libwebm, libyuv, nalloc), the example programs, the command line tools and their helpers, documentation sources.
# `configure` is run with --disable-examples --disable-tools --disable-unit-tests --disable-docs --disable-webm-io, and
# libs.mk includes none of these.
PRUNE=(test build_debug examples tools .gitignore
  third_party/googletest third_party/libwebm third_party/libyuv third_party/nalloc
  examples.mk tools.mk docs.mk vpxdec.c vpxenc.c webmdec.cc webmenc.cc webmdec.h webmenc.h
  y4minput.c y4minput.h y4menc.c y4menc.h ivfdec.c ivfdec.h ivfenc.c ivfenc.h rate_hist.c rate_hist.h
  vpxstats.c vpxstats.h video_reader.c video_reader.h video_writer.c video_writer.h tools_common.c tools_common.h
  args.c args.h md5_utils.c md5_utils.h warnings.c warnings.h
  usage.dox usage_cx.dox usage_dx.dox keywords.dox mainpage.dox libs.doxy_template)

pin() { # prints TAG and COMMIT of the current pin
  read -r tag commit < <(grep -v '^#' "$DEST/PIN" | head -n 1)
  echo "$tag $commit"
}

# make_tree TAG COMMIT DIR: the pruned upstream at TAG in DIR, after checking TAG's commit.
make_tree() {
  local tag=$1 commit=$2 dir=$3 work
  work=$(mktemp -d)
  trap 'rm -rf "$work"' RETURN
  git -c advice.detachedHead=false clone -q --depth 1 --branch "$tag" "$UPSTREAM" "$work/src"
  local got
  got=$(git -C "$work/src" rev-parse HEAD)
  if [[ "$got" != "$commit" ]]; then
    echo "libvpx.sh: tag $tag points at $got, expected $commit" >&2
    return 1
  fi
  mkdir -p "$dir"
  git -C "$work/src" archive HEAD | tar -x -C "$dir"
  for p in "${PRUNE[@]}"; do rm -rf "${dir:?}/$p"; done
}

case "${1:-}" in
fetch)
  if [[ $# -ge 3 ]]; then tag=$2 commit=$3; else read -r tag commit < <(pin); fi
  tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
  make_tree "$tag" "$commit" "$tmp/libvpx"
  keep=$(mktemp -d)
  for f in README.pyro.md PIN; do [[ -f "$DEST/$f" ]] && cp "$DEST/$f" "$keep/"; done
  rm -rf "$DEST"
  mv "$tmp/libvpx" "$DEST"
  cp "$keep"/* "$DEST/" 2>/dev/null || true
  echo "vendored libvpx $tag ($commit) into $DEST"
  ;;
check)
  read -r tag commit < <(pin)
  tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
  make_tree "$tag" "$commit" "$tmp/libvpx"
  if diff -r -x README.pyro.md -x PIN "$tmp/libvpx" "$DEST" >"$tmp/diff"; then
    echo "vendor/libvpx is upstream $tag ($commit) minus the pruned paths: no difference"
  else
    cat "$tmp/diff" | head -40
    echo "libvpx.sh: vendor/libvpx differs from upstream $tag" >&2
    exit 1
  fi
  ;;
latest)
  read -r tag commit < <(pin)
  newest=$(git ls-remote --tags --refs "$UPSTREAM" 'v1.*' | sed 's|.*refs/tags/||' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -n 1)
  echo "pinned: $tag   upstream newest release: $newest"
  if [[ "$newest" != "$tag" && "$(printf '%s\n%s\n' "$tag" "$newest" | sort -V | tail -n 1)" == "$newest" ]]; then
    echo "libvpx.sh: upstream has a newer release; read its CHANGELOG ($UPSTREAM/+/$newest/CHANGELOG) for decoder fixes" >&2
    exit 1
  fi
  ;;
*)
  sed -n '2,16p' "$0" >&2
  exit 2
  ;;
esac
