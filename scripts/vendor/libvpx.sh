#!/usr/bin/env bash
# vendor/libvpx: the VP8/VP9 decoder (BSD-3-Clause + the WebM patent grant), vendored from an exact upstream tag
# and checked against its commit hash. Files and directories the decoder library does not use are left out (the list
# is PRUNE below); everything else is `git archive <tag>` plus the patch in vendor/libvpx/UPSTREAM.patch, which is
# upstream commits made after the tag (named in README.pyro.md with their hashes) and one local change.
#
#   scripts/vendor/libvpx.sh fetch [TAG COMMIT]   Replaces vendor/libvpx from upstream (default: the pin in vendor/libvpx/PIN).
#                                                 To move to a new release: pass its tag and the commit the tag points at,
#                                                 then update vendor/libvpx/README.pyro.md and PIN.
#   scripts/vendor/libvpx.sh check                Rebuilds the pruned upstream in a temporary directory, applies UPSTREAM.patch and
#                                                 fails on any difference from vendor/libvpx (README.pyro.md, PIN and
#                                                 UPSTREAM.patch are ours). scripts/vendor/regen-patch libvpx --check
#                                                 proves the patch is the whole diff from upstream, as for the other vendors.
#   scripts/vendor/libvpx.sh patch                Rewrites UPSTREAM.patch as the diff from the pruned upstream to vendor/libvpx
#                                                 (after editing the tree or applying a commit with `git apply --directory`).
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
  for f in README.pyro.md PIN UPSTREAM.patch; do [[ -f "$DEST/$f" ]] && cp "$DEST/$f" "$keep/"; done
  rm -rf "$DEST"
  mv "$tmp/libvpx" "$DEST"
  cp "$keep"/* "$DEST/" 2>/dev/null || true
  if [[ -s "$DEST/UPSTREAM.patch" ]]; then (cd "$DEST" && git apply -p1 UPSTREAM.patch); fi
  echo "vendored libvpx $tag ($commit) into $DEST (UPSTREAM.patch applied; re-derive it when moving to a new tag)"
  ;;
check)
  read -r tag commit < <(pin)
  tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
  make_tree "$tag" "$commit" "$tmp/libvpx"
  (cd "$tmp/libvpx" && git apply -p1 "$OLDPWD/$DEST/UPSTREAM.patch")
  if diff -r -x README.pyro.md -x PIN -x UPSTREAM.patch "$tmp/libvpx" "$DEST" >"$tmp/diff"; then
    echo "vendor/libvpx is upstream $tag ($commit) minus the pruned paths, plus UPSTREAM.patch: no difference"
  else
    cat "$tmp/diff" | head -40
    echo "libvpx.sh: vendor/libvpx differs from upstream $tag" >&2
    exit 1
  fi
  ;;
patch)
  read -r tag commit < <(pin)
  tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
  make_tree "$tag" "$commit" "$tmp/a"
  mkdir -p "$tmp/w" && cp -R "$DEST" "$tmp/b" && rm -f "$tmp/b/README.pyro.md" "$tmp/b/PIN" "$tmp/b/UPSTREAM.patch"
  # git-dirs style, as scripts/vendor/regen-patch writes the other vendors' patches (see CRATES there).
  (cd "$tmp" && env -u GIT_DIR GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null git diff --no-index --no-prefix --no-renames --no-color --no-ext-diff --no-textconv --diff-algorithm=myers --abbrev=7 a b > patch.out || true)
  cp "$tmp/patch.out" "$DEST/UPSTREAM.patch"
  echo "wrote $DEST/UPSTREAM.patch ($(grep -c '^diff --git' "$DEST/UPSTREAM.patch") files)"
  ;;
latest)
  read -r tag commit < <(pin)
  newest=$(git ls-remote --tags --refs "$UPSTREAM" 'v1.*' | sed 's|.*refs/tags/||' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -n 1)
  echo "pinned: $tag   upstream newest release: $newest"
  # main moves on between releases and fixes land there first (d2413e2ca did): count what is
  # past the pin in the decoder's directories. Needs a clone, so it is a shallow one of main with the tag's history cut at the pin.
  work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
  if git clone -q --filter=blob:none --no-checkout "$UPSTREAM" "$work/m" 2>/dev/null && git -C "$work/m" rev-parse -q --verify "$commit^{commit}" >/dev/null; then
    n=$(git -C "$work/m" rev-list --count "$commit..origin/HEAD" -- vp8 vp9 vpx vpx_dsp vpx_mem vpx_scale vpx_util vpx_ports build configure)
    echo "upstream main has $n commits past the pin in the decoder directories (git -C <clone> log $commit..origin/HEAD -- vp8 vp9 vpx vpx_dsp vpx_mem vpx_scale vpx_util): read them"
  fi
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
